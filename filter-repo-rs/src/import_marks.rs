//! Decode the marks file shared by metadata repair and final map resolution.
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::TargetMarks;

pub(crate) fn read_marks(path: &Path, format: ObjectFormat) -> io::Result<TargetMarks> {
    let input = File::open(path)?;
    let marks = match format {
        ObjectFormat::Sha1 => TargetMarks::sha1(read_rows(input)?),
        ObjectFormat::Sha256 => TargetMarks::sha256(read_rows(input)?),
    };
    marks.ok_or_else(|| io::Error::other("duplicate target mark number"))
}

fn read_rows<const N: usize>(input: File) -> io::Result<Vec<(u32, [u8; N])>> {
    let mut rows = Vec::new();
    let mut reader = BufReader::new(input);
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let (mark, oid) = line
            .strip_suffix('\n')
            .ok_or_else(|| io::Error::other("incomplete target mark record"))?
            .trim_end_matches('\r')
            .split_once(' ')
            .ok_or_else(|| io::Error::other("invalid target mark record"))?;
        let number = mark
            .strip_prefix(':')
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&n| n > 0)
            .ok_or_else(|| io::Error::other("invalid target mark number"))?;
        let oid = oid.as_bytes();
        if !oid.iter().all(u8::is_ascii_hexdigit) || oid.iter().all(|&b| b == b'0') {
            return Err(io::Error::other("invalid target object ID"));
        }
        rows.push((
            number,
            oid.try_into()
                .map_err(|_| io::Error::other("invalid target object ID"))?,
        ));
        line.clear();
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn marks_accept_both_oid_widths_but_reject_invalid_records() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("target-marks");
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let id = "B".repeat(format.hex_len());
            fs::write(&path, format!(":1 {id}\r\n:2 {id}\n")).unwrap();
            let marks = read_marks(&path, format).unwrap();
            assert_eq!(marks.get(&1).unwrap(), id.as_bytes());
            assert_eq!(marks.get(&2).unwrap(), id.as_bytes());
        }
        for (line, error) in [
            ("bad", "invalid target mark record"),
            ("x value", "invalid target mark number"),
            (":3 1234", "invalid target object ID"),
            (
                ":4 gggggggggggggggggggggggggggggggggggggggg",
                "invalid target object ID",
            ),
        ] {
            fs::write(&path, format!("{line}\n")).unwrap();
            assert_eq!(
                read_marks(&path, ObjectFormat::Sha1)
                    .unwrap_err()
                    .to_string(),
                error
            );
        }
    }

    #[test]
    fn sparse_unsorted_marks_keep_original_bytes_and_reject_late_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("target-marks");
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            let mut content = String::new();
            let numbers = [1, 3, 4096, u32::MAX, 4, 2, 8000];
            for n in numbers {
                content.push_str(&format!(":{n} {n:0width$X}\n", width = format.hex_len()));
            }
            fs::write(&path, &content).unwrap();
            let marks = read_marks(&path, format).unwrap();
            for n in numbers {
                let expected = format!("{n:0width$X}", width = format.hex_len());
                assert_eq!(marks.get(&n).unwrap(), expected.as_bytes());
            }
            assert!(marks.get(&5).is_none());
            assert!(marks.get(&(u32::MAX - 1)).is_none());
            for n in [3, 2, u32::MAX] {
                let duplicate = format!(":{n} {}\n", "a".repeat(format.hex_len()));
                fs::write(&path, content.clone() + &duplicate).unwrap();
                assert_eq!(
                    read_marks(&path, format).unwrap_err().to_string(),
                    "duplicate target mark number"
                );
            }
        }
    }
}
