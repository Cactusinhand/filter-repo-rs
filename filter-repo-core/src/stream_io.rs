//! Fast-export framing and mirroring shared by commit, tag and blob handlers.
use std::io::{self, BufRead, Write};

use crate::limits::parse_data_size_header;
use crate::ports::ImportChannel;

/// Only mirror bytes consumed from the input. Replayed parser lines must not
/// appear a second time in the original dump.
pub(crate) struct StreamInput<'a, 'dump> {
    pub reader: &'a mut dyn BufRead,
    pub original: Option<&'dump mut dyn Write>,
}

impl StreamInput<'_, '_> {
    pub fn read_line(&mut self, line: &mut Vec<u8>) -> io::Result<usize> {
        line.clear();
        let read = self.reader.read_until(b'\n', line)?;
        if let Some(original) = &mut self.original {
            original.write_all(line)?;
        }
        Ok(read)
    }

    pub fn read_data(&mut self, header: &[u8]) -> io::Result<Vec<u8>> {
        let mut payload = vec![0; parse_data_size_header(header)?];
        self.reader.read_exact(&mut payload)?;
        if let Some(original) = &mut self.original {
            original.write_all(&payload)?;
        }
        Ok(payload)
    }
}

/// All transformed payloads need a new byte count (including binary data).
pub(crate) fn write_data(output: &mut dyn Write, payload: &[u8]) -> io::Result<()> {
    writeln!(output, "data {}", payload.len())?;
    output.write_all(payload)
}

/// Frame a single legacy data block without exposing the internal parser.
pub fn transform_data(
    header: &[u8],
    reader: &mut dyn BufRead,
    original: Option<&mut dyn Write>,
    output: &mut dyn Write,
    transform: impl FnOnce(Vec<u8>) -> Vec<u8>,
) -> io::Result<()> {
    if header.starts_with(b"data ") {
        let payload = StreamInput { reader, original }.read_data(header)?;
        write_data(output, &transform(payload))?;
    }
    Ok(())
}

/// Keep the debug output separate from importer control commands (get-mark).
/// On a broken pipe, stop processing and let finish report the Git exit status.
pub(crate) struct StreamOutput<'a, 'dump> {
    pub import: Option<&'a mut dyn ImportChannel>,
    pub filtered: Option<&'dump mut dyn Write>,
    pub broken: bool,
}

impl Write for StreamOutput<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(filtered) = &mut self.filtered {
            filtered.write_all(buf)?;
        }
        if let Some(import) = &mut self.import {
            if !self.broken {
                if let Err(e) = import.write_all(buf) {
                    if e.kind() != io::ErrorKind::BrokenPipe {
                        return Err(e);
                    }
                    self.broken = true;
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(import) = &mut self.import {
            import.flush()?;
        }
        if let Some(filtered) = &mut self.filtered {
            filtered.flush()?;
        }
        Ok(())
    }
}
