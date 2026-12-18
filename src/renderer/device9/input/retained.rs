//! A mapping owns the bytes and invalidates each intersecting view on write.
//! Only packets and the last submitted frame keep the decoded data alive.
use super::{Channels, IndexList, Material, Values, Vertices};
use std::ops::Range;
use std::sync::{Arc, Weak};
use windows::core::Result;

#[derive(PartialEq)]
enum Layout {
    Vertices {
        stride: u32,
        fvf: u32,
        channels: Channels,
        fixed_skin: bool,
    },
    Indices {
        width: u32,
        first: u32,
        count: u32,
    },
}

enum Data {
    Vertices(Weak<Vertices>),
    Short(Weak<Values<u16>>),
    Long(Weak<Values<u32>>),
}
struct Entry {
    range: Range<usize>,
    layout: Layout,
    data: Data,
}

#[derive(Default)]
pub(in super::super) struct Snapshots(Vec<Entry>);

impl Snapshots {
    pub(in super::super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(in super::super) fn written(&mut self, r: &Range<usize>) {
        self.0
            .retain(|e| e.range.end <= r.start || r.end <= e.range.start);
    }

    fn lookup(&self, range: &Range<usize>, layout: &Layout) -> Option<&Data> {
        self.0
            .iter()
            .find(|e| &e.range == range && &e.layout == layout)
            .map(|e| &e.data)
    }

    fn store(&mut self, range: Range<usize>, layout: Layout, data: Data) {
        self.0.retain(|e| e.range != range || e.layout != layout);
        if self.0.len() == 8 {
            self.0.remove(0);
        }
        self.0.push(Entry {
            range,
            layout,
            data,
        });
    }

    pub(super) fn vertices(
        &mut self,
        range: Range<usize>,
        material: &Material,
        read: impl FnOnce() -> Arc<Vertices>,
    ) -> Arc<Vertices> {
        let key = Layout::Vertices {
            stride: material.stride,
            fvf: material.fvf,
            channels: material.channels,
            fixed_skin: material.fixed_skin(),
        };
        if let Some(Data::Vertices(saved)) = self.lookup(&range, &key)
            && let Some(data) = saved.upgrade()
        {
            return data;
        }
        let data = read();
        self.store(range, key, Data::Vertices(Arc::downgrade(&data)));
        data
    }

    pub(super) fn indices(
        &mut self,
        range: Range<usize>,
        width: u32,
        first: u32,
        count: u32,
        read: impl FnOnce() -> Result<IndexList>,
    ) -> Result<IndexList> {
        let key = Layout::Indices {
            width,
            first,
            count,
        };
        let saved = match self.lookup(&range, &key) {
            Some(Data::Short(v)) => v.upgrade().map(IndexList::Short),
            Some(Data::Long(v)) => v.upgrade().map(IndexList::Long),
            _ => None,
        };
        if let Some(view) = saved {
            return Ok(view);
        }
        let view = read()?;
        let data = match &view {
            IndexList::Short(v) => Data::Short(Arc::downgrade(v)),
            IndexList::Long(v) => Data::Long(Arc::downgrade(v)),
            IndexList::Sequential => return Ok(view),
        };
        self.store(range, key, data);
        Ok(view)
    }
}

#[test]
fn saved_indices_require_unchanged_bytes_and_exact_vertex_range() {
    use crate::renderer::invalid;
    let mut saved = Snapshots::default();
    let miss = || Err(invalid("unexpected reuse"));
    let fresh = || Ok(IndexList::Short(Values::new(vec![2, 1, 0])));
    let first = saved.indices(4..10, 2, 7, 3, fresh).unwrap();
    let other = saved.indices(10..16, 2, 7, 3, fresh).unwrap();
    assert!(saved.indices(4..10, 2, 7, 2, miss).is_err());
    assert!(saved.indices(4..10, 2, 6, 3, miss).is_err());
    assert!(saved.indices(4..10, 4, 7, 3, miss).is_err());
    assert!(saved.indices(2..8, 2, 7, 3, miss).is_err());
    saved.written(&(0..4));
    assert_eq!(
        saved
            .indices(4..10, 2, 7, 3, miss)
            .unwrap()
            .bytes()
            .as_ptr(),
        first.bytes().as_ptr()
    );
    saved.written(&(9..10));
    assert!(saved.indices(4..10, 2, 7, 3, miss).is_err());
    assert_eq!(
        saved
            .indices(10..16, 2, 7, 3, miss)
            .unwrap()
            .bytes()
            .as_ptr(),
        other.bytes().as_ptr()
    );
    let weak = match &other {
        IndexList::Short(values) => Arc::downgrade(values),
        _ => unreachable!(),
    };
    drop(other);
    assert!(weak.upgrade().is_none());
    assert!(saved.indices(10..16, 2, 7, 3, miss).is_err());
    let live: Vec<_> = (0..12)
        .map(|id| saved.indices(4..10, 2, id, 3, fresh).unwrap())
        .collect();
    assert_eq!(saved.0.len(), 8);
    assert!(saved.indices(4..10, 2, 0, 3, miss).is_err());
    assert!(saved.indices(4..10, 2, 11, 3, miss).is_ok());
    saved.clear();
    assert!(saved.indices(4..10, 2, 11, 3, miss).is_err());
    assert_eq!(live.len(), 12);
}
