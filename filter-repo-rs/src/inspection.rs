//! Read-only inputs for repository analysis and detection. Object payloads
//! arrive one at a time; a caller need not materialize the full history.
use std::io;

pub(crate) struct Object {
    pub oid: String,
    pub kind: String,
    pub size: u64,
    pub paths: Vec<String>,
}

#[derive(Default)]
pub(crate) struct Inventory {
    pub objects: Vec<Object>,
}

pub(crate) trait ObjectReader {
    /// Unique objects reachable from all local refs, in traversal order.
    fn inventory(&self) -> io::Result<Inventory>;
    /// Visit requested objects in order, skipping missing objects.
    fn visit_objects(
        &self,
        objects: &[&Object],
        visit: &mut dyn FnMut(&Object, Vec<u8>),
    ) -> io::Result<()>;
}

#[derive(Default)]
pub(crate) struct Footprint {
    pub loose_objects: u64,
    pub loose_size_bytes: u64,
    pub packed_objects: u64,
    pub packed_size_bytes: u64,
}

pub(crate) struct CheckoutEntry<'a> {
    pub mode: &'a str,
    pub kind: &'a str,
    pub size: Option<u64>,
    pub path: &'a str,
}

pub(crate) trait RepositoryReader: ObjectReader {
    fn workdir(&self) -> String;
    fn footprint(&self) -> io::Result<Footprint>;
    fn refs(&self) -> io::Result<Vec<String>>;
    fn visit_checkout(&self, visit: &mut dyn FnMut(CheckoutEntry<'_>)) -> io::Result<()>;
}
