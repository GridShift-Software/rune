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

    /// Takes back what [`Self::fold`] did.
    #[doc(hidden)]
    #[inline]
    pub fn unfold(&mut self) {
        if let Some(folded) = self.folded.take() {
            self.unfold_cold(&folded);
        }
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
mod tests {
    use crate::{Facing, Icon, IconSource, TextSystem};

    static DOT: Icon = Icon { name: "fold-dot", view: 24.0, body: r#"<circle cx="12" cy="12" r="9" fill="currentColor"/>"# };
    static BAR: Icon = Icon { name: "fold-bar", view: 24.0, body: r#"<rect x="4" y="9" width="16" height="6" fill="currentColor"/>"# };

    fn place(ts: &mut TextSystem, icon: &'static Icon, size: f32) {
        ts.icon_quad_placed_source(&IconSource::Static(icon), size, [4.0, 4.0], Facing::Upright, 1.0).expect("a mask");
    }

    #[test]
    fn a_folded_page_comes_back_byte_for_byte_and_takes_new_masks() {
        let [mut ts, mut plain] = [(); 2].map(|()| TextSystem::default());
        for ts in [&mut ts, &mut plain] {
            ts.begin_frame();
            place(ts, &DOT, 18.0);
        }
        ts.atlas.fold();
        assert!(ts.atlas.data.is_empty() && ts.atlas.cpu_bytes() < plain.atlas.cpu_bytes() / 20);
        ts.atlas.unfold();
        assert_eq!(ts.atlas.data, plain.atlas.data);

        // A mask that comes while it is folded lies beside the old one.
        ts.atlas.fold();
        for ts in [&mut ts, &mut plain] {
            place(ts, &BAR, 18.0);
        }
        assert_eq!(ts.atlas.data, plain.atlas.data);

        // So does one of the next frame, on a new shelf. A page of two shelves stays as it is.
        ts.atlas.fold();
        for ts in [&mut ts, &mut plain] {
            ts.begin_frame();
            (0..90).for_each(|step| place(ts, &DOT, 20.0 + step as f32));
        }
        assert_eq!(ts.atlas.data, plain.atlas.data);
        ts.atlas.fold();
        assert!(!ts.atlas.data.is_empty());
    }

    #[test]
    fn a_page_that_is_released_while_folded_starts_empty() {
        let mut ts = TextSystem::default();
        ts.begin_frame();
        place(&mut ts, &DOT, 18.0);
        ts.atlas.fold();
        ts.release_masks();
        ts.atlas.unfold();
        assert!(ts.atlas.data.is_empty() && ts.atlas.cpu_bytes() == 0);
    }
}
