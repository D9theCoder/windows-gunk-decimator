//! Pure layout of the Disk Map. The area of each rectangle is proportional to its size.

use super::gfx::Rect;

/// Squarified treemap (Bruls, Huizing, van Wijk): keeps the rectangles close to squares, because
/// areas of long strips are hard to compare. `sizes` must be sorted from large to small. The
/// results have the same order and fill `area` completely.
pub fn squarify(sizes: &[f64], area: Rect) -> Vec<Rect> {
    let total: f64 = sizes.iter().sum();
    let mut out = Vec::with_capacity(sizes.len());
    if total <= 0.0 || area.w <= 0.0 || area.h <= 0.0 {
        out.resize(sizes.len(), Rect::new(area.x, area.y, 0.0, 0.0));
        return out;
    }
    let scale = f64::from(area.w) * f64::from(area.h) / total;
    let areas: Vec<f64> = sizes.iter().map(|s| s * scale).collect();
    let (mut x, mut y) = (f64::from(area.x), f64::from(area.y));
    let (mut w, mut h) = (f64::from(area.w), f64::from(area.h));

    let mut start = 0;
    while start < areas.len() {
        let side = w.min(h).max(f64::MIN_POSITIVE);
        let mut end = start + 1;
        let mut sum = areas[start];
        while end < areas.len() {
            let next = sum + areas[end];
            let worst_now = worst_ratio(areas[start], areas[end - 1], sum, side);
            if worst_ratio(areas[start], areas[end], next, side) > worst_now {
                break;
            }
            sum = next;
            end += 1;
        }
        let depth = if end == areas.len() {
            w.max(h)
        } else {
            sum / side
        };
        let mut offset = 0.0;
        for &part in &areas[start..end] {
            let length = if sum > 0.0 { part / sum * side } else { 0.0 };
            out.push(if w >= h {
                Rect::new(x as f32, (y + offset) as f32, depth as f32, length as f32)
            } else {
                Rect::new((x + offset) as f32, y as f32, length as f32, depth as f32)
            });
            offset += length;
        }
        if w >= h {
            x += depth;
            w = (w - depth).max(0.0);
        } else {
            y += depth;
            h = (h - depth).max(0.0);
        }
        start = end;
    }
    out
}

/// Longest side divided by the shortest side of the worst rectangle in a row.
fn worst_ratio(largest: f64, smallest: f64, sum: f64, side: f64) -> f64 {
    if smallest <= 0.0 || sum <= 0.0 {
        return f64::INFINITY;
    }
    let (side2, sum2) = (side * side, sum * sum);
    (side2 * largest / sum2).max(sum2 / (side2 * smallest))
}

/// How many of the `sizes` (large to small) get their own rectangle. The others are drawn as one
/// "smaller items" rectangle, because they would be too small to read or to click.
pub fn readable_count(sizes: &[u64], total: u64, area_px: f32, min_px: f32) -> usize {
    if total == 0 || area_px <= 0.0 {
        return 0;
    }
    let count =
        sizes.partition_point(|&s| s as f64 / total as f64 * area_px as f64 >= min_px as f64);
    // One left-over item does not need a group.
    if count + 1 == sizes.len() {
        sizes.len()
    } else {
        count
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// The nearest rectangle in a direction, for the arrow keys.
pub fn neighbor(rects: &[Rect], from: usize, direction: Direction) -> Option<usize> {
    let current = rects.get(from)?;
    let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| a1.min(b1) - a0.max(b0);
    let mut best: Option<(f32, f32, usize)> = None;
    for (index, rect) in rects.iter().enumerate() {
        let (distance, shared) = match direction {
            Direction::Left => (
                current.x - rect.right(),
                overlap(current.y, current.bottom(), rect.y, rect.bottom()),
            ),
            Direction::Right => (
                rect.x - current.right(),
                overlap(current.y, current.bottom(), rect.y, rect.bottom()),
            ),
            Direction::Up => (
                current.y - rect.bottom(),
                overlap(current.x, current.right(), rect.x, rect.right()),
            ),
            Direction::Down => (
                rect.y - current.bottom(),
                overlap(current.x, current.right(), rect.x, rect.right()),
            ),
        };
        if index == from || distance < -1.0 || shared <= 0.5 {
            continue;
        }
        let closer =
            best.is_none_or(|(d, s, _)| distance < d - 1.0 || (distance < d + 1.0 && shared > s));
        if closer {
            best = Some((distance, shared, index));
        }
    }
    best.map(|(_, _, index)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect::new(10.0, 20.0, 600.0, 400.0);

    #[test]
    fn areas_are_proportional_and_fill_the_view_without_overlap() {
        let sizes = [600.0, 600.0, 400.0, 300.0, 200.0, 200.0, 100.0];
        let rects = squarify(&sizes, AREA);
        let total: f64 = sizes.iter().sum();
        for (size, r) in sizes.iter().zip(&rects) {
            let expected = size / total * 240_000.0;
            assert!((f64::from(r.w * r.h) - expected).abs() < 1.0, "{r:?}");
            assert!(r.x >= AREA.x - 0.1 && r.right() <= AREA.right() + 0.1);
            assert!(r.y >= AREA.y - 0.1 && r.bottom() <= AREA.bottom() + 0.1);
            assert!((r.w / r.h).max(r.h / r.w) < 4.0, "long strip: {r:?}");
        }
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let w = a.right().min(b.right()) - a.x.max(b.x);
                let h = a.bottom().min(b.bottom()) - a.y.max(b.y);
                assert!(w < 0.1 || h < 0.1, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn extreme_and_empty_inputs_do_not_break_the_layout() {
        assert!(squarify(&[], AREA).is_empty());
        assert_eq!(squarify(&[0.0, 0.0], AREA).len(), 2);
        assert_eq!(squarify(&[5.0], AREA), [AREA]);
        assert_eq!(squarify(&[5.0, 1.0], Rect::default()).len(), 2);
        // 362 GB next to 1 byte and to an empty file.
        let rects = squarify(&[388_694_540_288.0, 1.0, 0.0], AREA);
        assert_eq!(rects.len(), 3);
        for r in rects {
            assert!(r.w.is_finite() && r.h.is_finite() && r.w >= 0.0 && r.h >= 0.0);
            assert!(r.right() <= AREA.right() + 0.1 && r.bottom() <= AREA.bottom() + 0.1);
        }
    }

    #[test]
    fn small_items_are_grouped() {
        let sizes = [500, 400, 90, 5, 3, 2];
        assert_eq!(readable_count(&sizes, 1000, 100_000.0, 1_000.0), 3);
        assert_eq!(readable_count(&sizes[..4], 995, 100_000.0, 1_000.0), 4);
        assert_eq!(readable_count(&sizes, 1000, 0.0, 1_000.0), 0);
        assert_eq!(readable_count(&[], 0, 100.0, 1.0), 0);
    }

    #[test]
    fn arrow_keys_reach_the_neighbor_with_the_longest_shared_edge() {
        // Left half, and a right half that is split into a tall and a short part.
        let rects = [
            Rect::new(0.0, 0.0, 50.0, 100.0),
            Rect::new(50.0, 0.0, 50.0, 70.0),
            Rect::new(50.0, 70.0, 50.0, 30.0),
        ];
        assert_eq!(neighbor(&rects, 0, Direction::Right), Some(1));
        assert_eq!(neighbor(&rects, 1, Direction::Down), Some(2));
        assert_eq!(neighbor(&rects, 2, Direction::Up), Some(1));
        assert_eq!(neighbor(&rects, 2, Direction::Left), Some(0));
        assert_eq!(neighbor(&rects, 0, Direction::Left), None);
        assert_eq!(neighbor(&rects, 9, Direction::Left), None);
    }
}
