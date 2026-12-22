//! Page 0 while nothing is drawn. A small view places a few masks at the left of the first shelf,
//! and each of that shelf's rows is [`ATLAS_SIZE`] texels long: twenty rows for a clock's digits are
//! 40 KiB. Folded, the page is the columns that hold masks.

use super::{ATLAS_SIZE, Atlas, AtlasBacking};

/// The first `width` texels of each of page 0's rows.
pub(super) struct Folded {
    width: usize,
    texels: Box<[u8]>,
}

impl Folded {
    pub(super) fn bytes(&self) -> usize { self.texels.len() }
}

impl Atlas {
    /// Folds page 0, for a CPU overlay at rest, unless that would save little. The page unfolds
    /// when the next frame begins, and before anything writes to it. Until then
    /// [`Self::page_data`] is empty, so a painter unfolds it first.
    #[doc(hidden)]
    pub fn fold(&mut self) {
        let width = self.shelf.first_shelf_width().filter(|width| width * 4 <= ATLAS_SIZE);
        let flat = self.backing == AtlasBacking::Cpu && !self.sparse.external_data && !self.data.is_empty();
        let Some(width) = width.filter(|_| flat) else { return };
        let width = width as usize;
        let rows = self.data.chunks_exact(ATLAS_SIZE as usize);
        self.folded = Some(Folded { width, texels: rows.flat_map(|row| &row[..width]).copied().collect() });
        self.data = Vec::new();
        self.sync_gauge();
    }

    /// Takes back what [`Self::fold`] did. Whether there was anything to take back.
    #[doc(hidden)]
    #[inline]
    pub fn unfold(&mut self) -> bool {
        let folded = self.folded.take();
        if let Some(folded) = &folded {
            self.unfold_cold(folded);
        }
        folded.is_some()
    }

    #[cold]
    fn unfold_cold(&mut self, Folded { width, texels }: &Folded) {
        let stride = ATLAS_SIZE as usize;
        let mut data = vec![0; texels.len() / width * stride];
        for (row, kept) in data.chunks_exact_mut(stride).zip(texels.chunks_exact(*width)) {
            row[..*width].copy_from_slice(kept);
        }
        self.data = data;
        self.sync_gauge();
    }
}

#[cfg(test)]
#[path = "fold_tests.rs"]
mod tests;
