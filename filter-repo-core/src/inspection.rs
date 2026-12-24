//! Read-only inputs for repository analysis and detection. Object payloads
//! arrive one at a time; a caller need not materialize the full history.
use std::io;

pub struct Object {
    pub oid: String,
    pub kind: String,
    pub size: u64,
    pub paths: Vec<String>,
}

#[derive(Default)]
pub struct Inventory {
    pub objects: Vec<Object>,
}

/// Reading the inventory and fetching its selected payloads can fail
/// independently, including when the source streams both incrementally.
#[derive(Debug)]
pub enum ObjectReadError {
    Inventory(io::Error),
    Scan(io::Error),
}

pub trait ObjectReader {
    /// Unique objects reachable from all local refs, in traversal order.
    fn inventory(&self) -> io::Result<Inventory>;
    /// Visit requested objects in order, skipping missing objects.
    fn visit_objects(
        &self,
        objects: &[&Object],
        visit: &mut dyn FnMut(&Object, Vec<u8>),
    ) -> io::Result<()>;

    /// Strict traversal. Every selected object must be delivered exactly once.
    /// Sources may override this to bound memory independently of history size.
    fn visit_selected(
        &self,
        select: &dyn Fn(&Object) -> io::Result<bool>,
        visit: &mut dyn FnMut(&Object, Vec<u8>) -> io::Result<()>,
    ) -> Result<(), ObjectReadError> {
        let inventory = self.inventory().map_err(ObjectReadError::Inventory)?;
        let mut selected = Vec::new();
        for object in &inventory.objects {
            if select(object).map_err(ObjectReadError::Inventory)? {
                selected.push(object);
            }
        }
        let mut result = Ok(());
        let mut count = 0;
        self.visit_objects(&selected, &mut |object, bytes| {
            if result.is_ok() {
                result = if selected
                    .get(count)
                    .is_some_and(|item| item.oid == object.oid)
                {
                    visit(object, bytes)
                } else {
                    Err(io::Error::other("incomplete scan: unexpected object"))
                };
                count += 1;
            }
        })
        .map_err(ObjectReadError::Scan)?;
        result.map_err(ObjectReadError::Scan)?;
        if count != selected.len() {
            return Err(ObjectReadError::Scan(io::Error::other(
                "incomplete scan: missing object",
            )));
        }
        Ok(())
    }

    /// Strict traversal with a reader limited to one object's payload. A
    /// successful visitor consumes every byte. In-memory implementations can
    /// reuse their existing traversal. Pipe adapters can avoid a full buffer.
    fn visit_selected_stream(
        &self,
        select: &dyn Fn(&Object) -> io::Result<bool>,
        visit: &mut dyn FnMut(&Object, &mut dyn io::BufRead) -> io::Result<()>,
    ) -> Result<(), ObjectReadError> {
        self.visit_selected(select, &mut |object, data| {
            if object.size != data.len() as u64 {
                return Err(io::Error::other("incomplete scan: object size mismatch"));
            }
            let mut reader = data.as_slice();
            visit(object, &mut reader)?;
            if !reader.is_empty() {
                return Err(io::Error::other("incomplete scan: unread object data"));
            }
            Ok(())
        })
    }
}

#[derive(Default)]
pub struct Footprint {
    pub loose_objects: u64,
    pub loose_size_bytes: u64,
    pub packed_objects: u64,
    pub packed_size_bytes: u64,
}

pub struct CheckoutEntry<'a> {
    pub mode: &'a str,
    pub kind: &'a str,
    pub size: Option<u64>,
    pub path: &'a str,
}

/// Two passes in traversal order. Only objects selected during the first
/// pass need payloads. A reader may release each record after the callback.
pub trait HistoryVisitor {
    fn select(&mut self, object: &Object) -> bool;
    fn begin_payloads(&mut self);
    fn payload(&mut self, object: &Object, data: &[u8]);
}

pub trait RepositoryReader: ObjectReader {
    /// Existing in-memory readers can use the inventory directly. Large
    /// sources can stream the same records and spool just the selected IDs.
    fn visit_history(&self, visitor: &mut dyn HistoryVisitor) -> io::Result<()> {
        let inventory = self.inventory()?;
        let selected: Vec<_> = inventory
            .objects
            .iter()
            .filter(|o| visitor.select(o))
            .collect();
        visitor.begin_payloads();
        if !selected.is_empty() {
            self.visit_objects(&selected, &mut |object, data| {
                visitor.payload(object, &data)
            })?;
        }
        Ok(())
    }

    fn workdir(&self) -> String;
    fn footprint(&self) -> io::Result<Footprint>;
    fn refs(&self) -> io::Result<Vec<String>>;
    fn visit_checkout(&self, visit: &mut dyn FnMut(CheckoutEntry<'_>)) -> io::Result<()>;
}
