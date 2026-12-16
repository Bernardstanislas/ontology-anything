//! Maps a document part's character offsets and frame numbers back to pages, slides,
//! sheets and cells, after a strategy has run. Strategies stay unaware of documents.

use tracing::debug;

use crate::ir::{DocLocator, OntologyIR, Provenance};

#[derive(Debug, Clone, Default)]
pub struct LocatorMap {
    /// Text parts: `(char_start, char_end, locator)` in offset order.
    pub spans: Vec<(usize, usize, DocLocator)>,
    /// Image parts: the locator of each image chunk, by frame index.
    pub frames: Vec<DocLocator>,
    /// Char offset where each text chunk starts, for provenances that only carry a chunk id.
    pub chunk_starts: Vec<usize>,
}

impl LocatorMap {
    /// The locator for a char offset: the span holding it, or the last one before it.
    pub fn at_char(&self, pos: usize) -> Option<&DocLocator> {
        let i = self.spans.partition_point(|s| s.0 <= pos);
        self.spans.get(i.checked_sub(1)?).map(|s| &s.2)
    }

    pub fn lookup(&self, p: &Provenance) -> Option<&DocLocator> {
        if !self.frames.is_empty() {
            return self.frames.get(p.frame_index.or(p.chunk_id)?);
        }
        let pos = p
            .char_start
            .or_else(|| p.chunk_id.and_then(|c| self.chunk_starts.get(c).copied()))?;
        self.at_char(pos)
    }

    /// Sets `p.doc` from the fact's own char range when it has one (a strategy may have
    /// copied its chunk's locator, which names only where the chunk starts), else keeps a
    /// locator already set, else uses the chunk's.
    fn fill(&self, p: &mut Provenance) -> bool {
        if self.frames.is_empty() {
            if let Some(loc) = p.char_start.and_then(|s| self.at_char(s)) {
                if p.doc != *loc {
                    debug!(char_start = ?p.char_start, from = %p.doc.describe(), to = %loc.describe(), "locator set from the fact's char range");
                    p.set_doc(loc.clone());
                }
                return true;
            }
        }
        if !p.doc.is_empty() {
            return true;
        }
        match self.lookup(p) {
            Some(loc) => {
                p.set_doc(loc.clone());
                // A frame number means nothing for a document page image.
                if !self.frames.is_empty() {
                    p.frame_index = None;
                }
                true
            }
            None => false,
        }
    }

    /// Sets the document locator on every provenance and passage of `ir`.
    pub fn apply(&self, ir: &mut OntologyIR) {
        let (mut hit, mut miss) = (0usize, 0usize);
        let mut count = |ok: bool| if ok { hit += 1 } else { miss += 1 };
        for e in &mut ir.entities {
            for p in &mut e.provenance {
                count(self.fill(p));
            }
        }
        for r in &mut ir.relations {
            for p in &mut r.provenance {
                count(self.fill(p));
            }
        }
        for h in &mut ir.held {
            if let Some(p) = h.provenance.as_mut() {
                count(self.fill(p));
            }
        }
        for ps in &mut ir.passages {
            let loc = if let Some(rest) = ps.locator.strip_prefix("chars ") {
                rest.split('-')
                    .next()
                    .and_then(|a| a.parse::<usize>().ok())
                    .and_then(|a| self.at_char(a))
            } else if let Some(rest) = ps.locator.strip_prefix("frame ") {
                rest.parse::<usize>().ok().and_then(|f| self.frames.get(f))
            } else if let Some(rest) = ps.locator.strip_prefix("chunk ") {
                rest.parse::<usize>()
                    .ok()
                    .and_then(|c| self.chunk_starts.get(c))
                    .and_then(|&a| self.at_char(a))
            } else {
                None
            };
            if let Some(l) = loc {
                ps.locator = l.describe();
            }
        }
        debug!(located = hit, unlocated = miss, "document locators applied");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Modality;

    #[test]
    fn finds_spans_and_frames() {
        let page = |n| DocLocator {
            page: Some(n),
            ..DocLocator::default()
        };
        let map = LocatorMap {
            spans: vec![(0, 10, page(1)), (10, 30, page(2))],
            frames: vec![],
            chunk_starts: vec![0, 12],
        };
        assert_eq!(map.at_char(0), Some(&page(1)));
        assert_eq!(map.at_char(10), Some(&page(2)));
        assert_eq!(map.at_char(99), Some(&page(2)));
        let mut p = Provenance::empty(Modality::Text);
        p.chunk_id = Some(1);
        assert_eq!(map.lookup(&p), Some(&page(2)));

        let frames = LocatorMap {
            spans: vec![],
            frames: vec![page(4)],
            chunk_starts: vec![],
        };
        let mut p = Provenance::empty(Modality::Image);
        p.frame_index = Some(0);
        assert!(frames.fill(&mut p));
        assert_eq!(p.doc.page, Some(4));
        assert_eq!(p.frame_index, None);
        assert_eq!(p.to_locator(), "page 4");
    }
}
