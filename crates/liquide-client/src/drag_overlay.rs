//! Experimental client-side drag outline. This module has no wire effects.

/// Integer rectangle in remote-desktop pixel coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutlineRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// A self-contained overlay update. `None` removes the outline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DragUpdate {
    pub generation: u64,
    pub sequence: u64,
    pub outline: Option<OutlineRect>,
}

/// One overlay per viewport. The compositor must draw this on a separate
/// layer and invalidate both the old and new strips; never paint into the
/// decoded backing frame.
#[derive(Debug, Default)]
pub struct DragOverlay {
    generation: Option<u64>,
    sequence: Option<u64>,
    outline: Option<OutlineRect>,
}

impl DragOverlay {
    /// Switch capability/connection or display coordinate spaces.
    /// The caller assigns a fresh generation for each enabled view.
    pub fn reset(&mut self, generation: Option<u64>) {
        self.generation = generation;
        self.sequence = None;
        self.outline = None;
    }

    /// Accept only a newer update for the current negotiated view.
    pub fn apply(&mut self, update: DragUpdate) -> bool {
        if self.generation != Some(update.generation)
            || self.sequence.is_some_and(|last| update.sequence <= last)
        {
            return false;
        }
        self.sequence = Some(update.sequence);
        self.outline = update.outline.filter(|r| r.width != 0 && r.height != 0);
        true
    }

    /// Return up to four clipped, nonoverlapping border strips. Clip each
    /// strip individually, not the box, so clipping never invents an edge.
    /// i64 arithmetic covers the entire i32-origin / u32-size input range.
    pub fn strips(&self, width: u32, height: u32) -> [Option<OutlineRect>; 4] {
        let Some(r) = self.outline else {
            return [None; 4];
        };
        let x = i64::from(r.x);
        let y = i64::from(r.y);
        let right = x + i64::from(r.width);
        let bottom = y + i64::from(r.height);
        let inner_top = (y + 1).min(bottom);
        let inner_bottom = (bottom - 1).max(inner_top);
        let clip = |x0: i64, y0: i64, x1: i64, y1: i64| {
            let left = x0.max(0);
            let top = y0.max(0);
            let right = x1.min(i64::from(width));
            let bottom = y1.min(i64::from(height));
            if right <= left || bottom <= top {
                return None;
            }
            Some(OutlineRect {
                x: i32::try_from(left).ok()?,
                y: i32::try_from(top).ok()?,
                width: u32::try_from(right - left).ok()?,
                height: u32::try_from(bottom - top).ok()?,
            })
        };
        [
            clip(x, y, right, inner_top),
            clip(x, bottom - 1, right, bottom).filter(|_| r.height > 1),
            clip(x, inner_top, x + 1, inner_bottom),
            clip(right - 1, inner_top, right, inner_bottom).filter(|_| r.width > 1),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> OutlineRect {
        OutlineRect {
            x,
            y,
            width,
            height,
        }
    }

    fn set(generation: u64, sequence: u64, outline: Option<OutlineRect>) -> DragUpdate {
        DragUpdate {
            generation,
            sequence,
            outline,
        }
    }

    #[test]
    fn disabled_and_reconnected_views_ignore_old_updates() {
        let mut overlay = DragOverlay::default();
        let update = set(1, 0, Some(rect(2, 2, 100, 100)));
        assert!(!overlay.apply(update));
        overlay.reset(Some(1));
        assert!(overlay.apply(update));
        overlay.reset(Some(2));
        assert_eq!(overlay.strips(7680, 4320), [None; 4]);
        assert!(!overlay.apply(update));
        assert!(overlay.apply(set(2, 0, update.outline)));
        overlay.reset(None);
        assert_eq!(overlay.strips(7680, 4320), [None; 4]);
    }

    #[test]
    fn late_moves_cannot_restore_a_cleared_outline() {
        let mut overlay = DragOverlay::default();
        overlay.reset(Some(5));
        assert!(overlay.apply(set(5, 6, Some(rect(2, 2, 100, 100)))));
        assert!(overlay.apply(set(5, 8, None)));
        assert!(!overlay.apply(set(5, 7, Some(rect(6, 8, 100, 100)))));
        assert_eq!(overlay.strips(7680, 4320), [None; 4]);
    }

    #[test]
    fn clips_edges_without_inventing_a_border() {
        let mut overlay = DragOverlay::default();
        overlay.reset(Some(1));
        assert!(overlay.apply(set(1, 0, Some(rect(-2, 1, 6, 5)))));
        assert_eq!(
            overlay.strips(7680, 4320),
            [
                Some(rect(0, 1, 4, 1)),
                Some(rect(0, 5, 4, 1)),
                None,
                Some(rect(3, 2, 1, 3))
            ]
        );
        assert!(overlay.apply(set(
            1,
            1,
            Some(rect(i32::MIN, i32::MIN, u32::MAX, u32::MAX))
        )));
        assert_eq!(overlay.strips(7680, 4320), [None; 4]);
    }

    #[test]
    fn single_pixel_outlines_draw_once() {
        let mut overlay = DragOverlay::default();
        overlay.reset(Some(1));
        assert!(overlay.apply(set(1, 0, Some(rect(5, 5, 1, 1)))));
        assert_eq!(
            overlay.strips(7680, 4320),
            [Some(rect(5, 5, 1, 1)), None, None, None]
        );
    }
}
