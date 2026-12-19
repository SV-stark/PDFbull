use super::ribbon::PageLayoutMode;
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::gpui::{BorderStyle, fill, outline};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::ops::Range;

/// Vertical padding on the canvas scroll container (`.py_8()` = 2rem).
/// Kept in sync with the layout below so scroll maths and layout agree.
const CANVAS_PADDING_Y: f32 = 32.0;
/// Gap between page cards in Continuous mode (`.gap_6()` = 1.5rem).
const CANVAS_PAGE_GAP: f32 = 24.0;
/// Hard cap on the number of page cards built per frame, independent of layout
/// state. ~5 screens' worth at typical page sizes; anything beyond this is
/// cheap to rebuild on the next scroll.
const MAX_CARD_WINDOW: usize = 48;

/// Map an overlay rect from unrotated document space into the space of the
/// rendered bitmap, which already has `rotation` applied.
///
/// Overlays (annotations, search hits, text selection, the text layer used for
/// hit-testing) are all stored in unrotated page coordinates, but
/// `with_page_rotation` bakes the rotation into the bitmap before the canvas
/// ever sees it. Painting one against the other without this transform puts
/// every overlay in the wrong place on any document with a non-zero `/Rotate`,
/// and on every page after the user rotates.
///
/// `page_width`/`page_height` are the *unrotated* page dimensions; the result
/// is expressed in the rotated frame, so its extents swap for 90/270.
/// Join a slice of text items into the text the user actually selected,
/// mirroring zpdf's `spans_to_text` word-gap heuristic: items are clustered
/// into baseline lines using a half-line tolerance and sorted horizontally
/// by x to prevent floating-point baseline jitter from scrambling word order.
/// Glyphs on the same baseline are concatenated directly when the gap between
/// them is small (inside a word) and separated by a space otherwise. Newlines
/// separate distinct lines.
/// Cluster text items into visual baseline lines sorted left-to-right within
/// each line, keeping sub/superscripts with their parent line without letting
/// large headings merge adjacent body text lines.
pub fn cluster_text_lines(items: &[crate::models::TextItem]) -> Vec<Vec<&crate::models::TextItem>> {
    let mut sorted: Vec<&crate::models::TextItem> = items
        .iter()
        .filter(|it| {
            it.x.is_finite() && it.y.is_finite() && it.width.is_finite() && it.height.is_finite()
        })
        .collect();
    if sorted.is_empty() {
        return Vec::new();
    }
    sorted.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut lines: Vec<Vec<&crate::models::TextItem>> = Vec::new();
    // Track the tallest item per line as anchor so a leading superscript
    // does not force body words onto separate lines.
    let mut anchors: Vec<&crate::models::TextItem> = Vec::new();

    for item in sorted {
        let mut matched_idx: Option<usize> = None;
        if let Some(anchor) = anchors.last() {
            let idx = anchors.len() - 1;
            let min_h = anchor.height.min(item.height);
            let max_h = anchor.height.max(item.height);
            let same_line = if min_h >= max_h * 0.68 {
                let tol = (min_h * 0.5).max(3.0);
                (item.y - anchor.y).abs() <= tol
            } else {
                // Keep sub/superscripts attached when vertically overlapping a
                // same-line anchor, while excluding distinct heading/body jumps.
                let overlap =
                    (anchor.y + anchor.height).min(item.y + item.height) - anchor.y.max(item.y);
                let item_cy = item.y + item.height * 0.5;
                let anchor_cy = anchor.y + anchor.height * 0.5;
                min_h >= max_h * 0.4 && overlap > 0.0 && (item_cy - anchor_cy).abs() <= max_h * 0.65
            };
            if same_line {
                matched_idx = Some(idx);
            }
        }
        if let Some(idx) = matched_idx {
            lines[idx].push(item);
            if item.height > anchors[idx].height {
                anchors[idx] = item;
            }
        } else {
            lines.push(vec![item]);
            anchors.push(item);
        }
    }

    for line in &mut lines {
        line.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
    }
    lines
}

/// Detect whether a multi-line drag stays strictly within one side of an
/// uncrossed vertical column gutter in `lines[first_idx..=last_idx]`, returning
/// `(min_allowed_center_x, max_allowed_center_x)`.
fn column_x_bounds_for_drag(
    lines: &[Vec<&crate::models::TextItem>],
    first_idx: usize,
    last_idx: usize,
    start_x: f32,
    end_x: f32,
) -> (f32, f32) {
    let mut height_sum = 0.0_f32;
    let mut count = 0_usize;
    let mut intervals: Vec<(f32, f32)> = Vec::new();
    for line in &lines[first_idx..=last_idx] {
        for it in line {
            height_sum += it.height;
            count += 1;
            let x0 = it.x;
            let x1 = (it.x + it.width).max(it.x);
            intervals.push((x0, x1));
        }
    }
    if intervals.is_empty() {
        return (f32::NEG_INFINITY, f32::INFINITY);
    }
    let avg_h = height_sum / count.max(1) as f32;
    let min_col_gap = (avg_h * 1.8).clamp(18.0, 40.0);

    intervals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut bands: Vec<(f32, f32)> = Vec::with_capacity(4);
    for (x0, x1) in intervals {
        if let Some(last) = bands.last_mut()
            && x0 - last.1 < min_col_gap
        {
            last.1 = last.1.max(x1);
        } else {
            bands.push((x0, x1));
        }
    }
    if bands.len() <= 1 {
        return (f32::NEG_INFINITY, f32::INFINITY);
    }

    let mut lower = f32::NEG_INFINITY;
    let mut upper = f32::INFINITY;
    for pair in bands.windows(2) {
        let mid = (pair[0].1 + pair[1].0) * 0.5;
        // Require at least two selected rows to populate both sides of `mid`
        // so a single-line heading or caption does not create a fake column.
        let two_sided_rows = lines[first_idx..=last_idx]
            .iter()
            .filter(|line| {
                let has_left = line.iter().any(|it| it.x + it.width * 0.5 < mid);
                let has_right = line.iter().any(|it| it.x + it.width * 0.5 >= mid);
                has_left && has_right
            })
            .count();
        if two_sided_rows < 2 {
            continue;
        }
        if start_x <= mid && end_x <= mid {
            upper = upper.min(mid);
        } else if start_x >= mid && end_x >= mid {
            lower = lower.max(mid);
        }
    }
    (lower, upper)
}

pub fn join_selected_text_items(items: &[crate::models::TextItem]) -> String {
    let lines = cluster_text_lines(items);
    if lines.is_empty() {
        return String::new();
    }

    // Concatenate words with spaces and lines with newlines.
    let mut combined = String::new();
    for (line_idx, line) in lines.iter().enumerate() {
        if line_idx > 0 && !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        let mut prev_end_x: Option<f32> = None;
        for item in line {
            if let Some(px) = prev_end_x {
                let gap = item.x - px;
                let needs_space = gap > item.height * 0.18
                    && !combined.ends_with(char::is_whitespace)
                    && !item.text.starts_with(char::is_whitespace);
                if needs_space {
                    combined.push(' ');
                }
            }
            combined.push_str(&item.text);
            prev_end_x = Some(item.x + item.width);
        }
    }
    combined
}

/// Select the word at `(x, y)` in unrotated page space, coalescing adjacent
/// same-line glyphs separated by less than a word-space gap (`height * 0.25`).
/// Returns `(word_text, (x0, y0, x1, y1))` if a word is near `(x, y)`.
pub fn select_word_at_point_in_items(
    items: &[crate::models::TextItem],
    x: f32,
    y: f32,
) -> Option<(String, (f32, f32, f32, f32))> {
    let mut target: Option<&crate::models::TextItem> = None;
    let mut best_dist = f32::INFINITY;
    for item in items {
        if item.text.trim().is_empty() {
            continue;
        }
        let inside_x = x >= item.x && x <= item.x + item.width;
        let inside_y = y >= item.y && y <= item.y + item.height;
        if inside_x && inside_y {
            target = Some(item);
            break;
        }
        let dx = if x < item.x {
            item.x - x
        } else if x > item.x + item.width {
            x - (item.x + item.width)
        } else {
            0.0
        };
        let dy = if y < item.y {
            item.y - y
        } else if y > item.y + item.height {
            y - (item.y + item.height)
        } else {
            0.0
        };
        let dist = dx * dx + dy * dy;
        if dist < best_dist && dist < (item.height * item.height * 2.0) {
            best_dist = dist;
            target = Some(item);
        }
    }
    let target = target?;

    let lines = cluster_text_lines(items);
    let mut matched_pos: Option<(usize, usize)> = None;
    let mut best_match_err = f32::INFINITY;
    for (li, line) in lines.iter().enumerate() {
        for (ii, item) in line.iter().enumerate() {
            let err = (item.x - target.x).abs()
                + (item.y - target.y).abs()
                + (item.width - target.width).abs();
            if err < best_match_err {
                best_match_err = err;
                matched_pos = Some((li, ii));
            }
        }
    }
    let (line_idx, item_idx) = matched_pos?;
    let line = &lines[line_idx];

    let is_same_word = |left: &crate::models::TextItem, right: &crate::models::TextItem| -> bool {
        if left.text.trim().is_empty() || right.text.trim().is_empty() {
            return false;
        }
        if left.text.ends_with(char::is_whitespace) || right.text.starts_with(char::is_whitespace) {
            return false;
        }
        let gap = right.x - (left.x + left.width);
        gap <= right.height * 0.18
    };

    let mut left_idx = item_idx;
    while left_idx > 0 && is_same_word(line[left_idx - 1], line[left_idx]) {
        left_idx -= 1;
    }
    let mut right_idx = item_idx;
    while right_idx + 1 < line.len() && is_same_word(line[right_idx], line[right_idx + 1]) {
        right_idx += 1;
    }

    let mut word = String::new();
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for item in &line[left_idx..=right_idx] {
        word.push_str(&item.text);
        x0 = x0.min(item.x);
        y0 = y0.min(item.y);
        x1 = x1.max(item.x + item.width);
        y1 = y1.max(item.y + item.height);
    }

    Some((word, (x0, y0, x1, y1)))
}

/// Select text items in reading order between two points in unrotated page space.
///
/// Supports both single-line selection and multi-line continuous text selection.
/// When dragging across multiple lines, standard linear document selection includes:
/// - on the starting line: all items from `start_x` to the end of that line,
/// - on intermediate lines: all items on those lines,
/// - on the ending line: all items from the start of that line to `end_x`.
///
/// Empty margin drags and same-column drags in multi-column layouts are constrained
/// so adjacent columns or distant blank space are not swept up. If linear flow
/// matches nothing within the text band, falls back to a 2D bounding box test.
pub fn select_text_items_in_range(
    items: &[crate::models::TextItem],
    start_x: f32,
    start_y: f32,
    end_x: f32,
    end_y: f32,
) -> Vec<crate::models::TextItem> {
    if items.is_empty()
        || !start_x.is_finite()
        || !start_y.is_finite()
        || !end_x.is_finite()
        || !end_y.is_finite()
    {
        return Vec::new();
    }

    let lines = cluster_text_lines(items);
    if lines.is_empty() {
        return Vec::new();
    }

    let line_bounds: Vec<(f32, f32)> = lines
        .iter()
        .map(|line| {
            let top = line.iter().map(|it| it.y).fold(f32::INFINITY, f32::min);
            let bot = line
                .iter()
                .map(|it| it.y + it.height)
                .fold(f32::NEG_INFINITY, f32::max);
            (top, bot)
        })
        .collect();

    // Do not select across distant text when the entire drag stays in blank
    // vertical whitespace outside every line's vertical proximity band.
    let drag_min_y = start_y.min(end_y);
    let drag_max_y = start_y.max(end_y);
    let touches_any_line = line_bounds.iter().any(|&(top, bot)| {
        let pad = ((bot - top) * 0.5).max(4.0);
        drag_max_y >= top - pad && drag_min_y <= bot + pad
    });
    if !touches_any_line {
        return Vec::new();
    }

    let find_closest_line = |y: f32| -> usize {
        let mut best_idx = 0;
        let mut best_dist = f32::INFINITY;
        for (i, &(line_top, line_bottom)) in line_bounds.iter().enumerate() {
            let dist = if y < line_top {
                line_top - y
            } else if y > line_bottom {
                y - line_bottom
            } else {
                0.0
            };
            if dist < best_dist {
                best_dist = dist;
                best_idx = i;
            }
        }
        best_idx
    };

    let start_line_idx = find_closest_line(start_y);
    let end_line_idx = find_closest_line(end_y);

    let mut matched: Vec<crate::models::TextItem> = Vec::new();

    if start_line_idx == end_line_idx {
        // Single-line selection: select items between min_x and max_x on this line
        let min_x = start_x.min(end_x);
        let max_x = start_x.max(end_x);
        for item in &lines[start_line_idx] {
            let ix2 = item.x + item.width;
            if ix2 >= min_x && item.x <= max_x {
                matched.push((*item).clone());
            }
        }
    } else {
        // Multi-line selection: determine top line vs bottom line
        let (first_line_idx, last_line_idx, first_x, last_x) = if start_line_idx < end_line_idx {
            (start_line_idx, end_line_idx, start_x, end_x)
        } else {
            (end_line_idx, start_line_idx, end_x, start_x)
        };

        let (col_min_x, col_max_x) =
            column_x_bounds_for_drag(&lines, first_line_idx, last_line_idx, start_x, end_x);
        let in_col = |it: &crate::models::TextItem| -> bool {
            let cx = it.x + it.width * 0.5;
            cx >= col_min_x && cx <= col_max_x
        };

        // Ensure a drag performed wholly in an empty left or right margin
        // outside the column's horizontal text block does not select lines.
        let mut block_min_x = f32::INFINITY;
        let mut block_max_x = f32::NEG_INFINITY;
        for line in &lines[first_line_idx..=last_line_idx] {
            for item in line {
                if in_col(item) {
                    block_min_x = block_min_x.min(item.x);
                    block_max_x = block_max_x.max(item.x + item.width);
                }
            }
        }
        let drag_min_x = start_x.min(end_x);
        let drag_max_x = start_x.max(end_x);
        if !block_min_x.is_finite() || drag_max_x < block_min_x || drag_min_x > block_max_x {
            return Vec::new();
        }

        for (l_idx, line) in lines
            .iter()
            .enumerate()
            .take(last_line_idx + 1)
            .skip(first_line_idx)
        {
            if l_idx == first_line_idx {
                for item in line {
                    if in_col(item) && item.x + item.width >= first_x {
                        matched.push((*item).clone());
                    }
                }
            } else if l_idx == last_line_idx {
                for item in line {
                    if in_col(item) && item.x <= last_x {
                        matched.push((*item).clone());
                    }
                }
            } else {
                for item in line {
                    if in_col(item) {
                        matched.push((*item).clone());
                    }
                }
            }
        }
    }

    // Fallback to 2D bounding box (or transformed 4-corner quad when present)
    if matched.is_empty() {
        let min_x = start_x.min(end_x);
        let max_x = start_x.max(end_x);
        for item in items {
            if item_intersects_rect(item, min_x, drag_min_y, max_x, drag_max_y) {
                matched.push(item.clone());
            }
        }
    }

    matched
}

/// Test whether a point `(px, py)` in unrotated page space lies inside a
/// transformed 4-corner selection quad `[q0, q1, q2, q3]`, using the same
/// parallelogram basis test as `zpdf::TextGlyph::contains`.
fn quad_contains_point(quad: [(f32, f32); 4], px: f32, py: f32) -> bool {
    if !px.is_finite() || !py.is_finite() {
        return false;
    }
    let p = quad[0];
    let ux = quad[1].0 - p.0;
    let uy = quad[1].1 - p.1;
    let vx = quad[3].0 - p.0;
    let vy = quad[3].1 - p.1;
    let det = ux * vy - uy * vx;
    if !det.is_finite() || det == 0.0 {
        return false;
    }
    let dx = px - p.0;
    let dy = py - p.1;
    let a = (dx * vy - dy * vx) / det;
    let b = (ux * dy - uy * dx) / det;
    (0.0..=1.0).contains(&a) && (0.0..=1.0).contains(&b)
}

/// Test whether a `TextItem` (using its exact `quad` when present, or its
/// axis-aligned rect) intersects `[min_x, min_y, max_x, max_y]`.
fn item_intersects_rect(
    item: &crate::models::TextItem,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
) -> bool {
    let ix2 = item.x + item.width;
    let iy2 = item.y + item.height;
    if ix2 < min_x || item.x > max_x || iy2 < min_y || item.y > max_y {
        return false;
    }
    if let Some(quad) = item.quad {
        // If any quad corner is inside the rect, or any rect corner is inside the quad,
        // or the rect center is inside the quad, they intersect.
        if quad
            .iter()
            .any(|&(qx, qy)| qx >= min_x && qx <= max_x && qy >= min_y && qy <= max_y)
        {
            return true;
        }
        let corners = [
            (min_x, min_y),
            (max_x, min_y),
            (max_x, max_y),
            (min_x, max_y),
            ((min_x + max_x) * 0.5, (min_y + max_y) * 0.5),
        ];
        return corners
            .iter()
            .any(|&(cx, cy)| quad_contains_point(quad, cx, cy));
    }
    true
}

/// Map an overlay rect (top-left origin, unrotated document space) into the
/// coordinates of the *rendered* bitmap, which zpdf rotates by the page's
/// `/Rotate` plus the view rotation.
///
/// The quarter-turn cases follow zpdf's matrices (`zpdf-content`'s
/// `with_page_rotation`: 90 is `(0,-1,1,0,0,W)`, 270 is `(0,1,-1,0,H,0)`)
/// composed with the renderer's y-flip (`device_y = rect_y1 - pdf_y`). For a
/// 90° turn a top-left overlay rect `(x, y, w, h)` therefore lands at
/// `(H - y - h, x, h, w)` — note the *height* edge, not the width.
pub fn overlay_rect_in_rotated_space(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    page_width: f32,
    page_height: f32,
    rotation: i32,
) -> (f32, f32, f32, f32) {
    match rotation.rem_euclid(360) {
        90 => (page_height - (y + height), x, height, width),
        180 => (
            page_width - (x + width),
            page_height - (y + height),
            width,
            height,
        ),
        270 => (y, page_width - (x + width), height, width),
        _ => (x, y, width, height),
    }
}

/// The inverse of [`overlay_rect_in_rotated_space`]: map a rect measured in the
/// rendered (rotated) bitmap back into unrotated document space.
///
/// Needed for hit-testing. A drag selects a region of the bitmap the user can
/// see, but the text layer it is matched against lives in unrotated space, so
/// the selection rectangle has to be pulled back before comparing.
pub fn rotated_rect_to_overlay_space(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    page_width: f32,
    page_height: f32,
    rotation: i32,
) -> (f32, f32, f32, f32) {
    match rotation.rem_euclid(360) {
        90 => (y, page_height - x - width, height, width),
        180 => (
            page_width - x - width,
            page_height - y - height,
            width,
            height,
        ),
        270 => (page_width - y - height, x, height, width),
        _ => (x, y, width, height),
    }
}

/// Map a single point from unrotated document space into the rendered
/// (rotated) bitmap's space.
///
/// [`overlay_rect_in_rotated_space`] is this transform applied to a whole
/// rect, but it normalises the corners: a line drawn bottom-left to top-right
/// and one drawn top-right to bottom-left produce the same rect, so the
/// direction is lost. Lines and arrows need the endpoints, hence this.
pub fn overlay_point_in_rotated_space(
    x: f32,
    y: f32,
    page_width: f32,
    page_height: f32,
    rotation: i32,
) -> (f32, f32) {
    match rotation.rem_euclid(360) {
        90 => (page_height - y, x),
        180 => (page_width - x, page_height - y),
        270 => (y, page_width - x),
        _ => (x, y),
    }
}

/// The inverse of [`overlay_point_in_rotated_space`]: map a single point from
/// the rendered (rotated) bitmap back into unrotated document space.
///
/// Lines and arrows are stored as an origin plus a *signed* width/height, so
/// the drag endpoints have to be pulled back individually rather than as a
/// normalised rect — otherwise every line drawn bottom-left to top-right is
/// saved as its mirror image.
pub fn rotated_point_to_overlay_space(
    x: f32,
    y: f32,
    page_width: f32,
    page_height: f32,
    rotation: i32,
) -> (f32, f32) {
    match rotation.rem_euclid(360) {
        90 => (y, page_height - x),
        180 => (page_width - x, page_height - y),
        270 => (page_width - y, x),
        _ => (x, y),
    }
}

/// Paint a straight segment of `thickness` as a quad.
///
/// `paint_quad` only draws axis-aligned rectangles, so the old preview of a
/// line was a horizontal bar at the bottom of its box — visibly not the line
/// that got saved. Building the quad as a path lets the preview match the
/// document for any direction.
fn paint_segment(
    window: &mut Window,
    from: Point<Pixels>,
    to: Point<Pixels>,
    thickness: f32,
    color: Hsla,
) {
    let (x1, y1) = (f32::from(from.x), f32::from(from.y));
    let (x2, y2) = (f32::from(to.x), f32::from(to.y));
    let (dx, dy) = (x2 - x1, y2 - y1);
    let len = (dx * dx + dy * dy).sqrt();
    if !len.is_finite() || len < 0.01 {
        return;
    }
    let half = thickness.max(1.0) / 2.0;
    let (nx, ny) = (-dy / len * half, dx / len * half);
    let at = |x: f32, y: f32| point(px(x), px(y));
    let mut path = PathBuilder::fill();
    path.move_to(at(x1 + nx, y1 + ny));
    path.line_to(at(x2 + nx, y2 + ny));
    path.line_to(at(x2 - nx, y2 - ny));
    path.line_to(at(x1 - nx, y1 - ny));
    path.line_to(at(x1 + nx, y1 + ny));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// Paint an ellipse inside `bounds`, filled or as a stroked ring.
fn paint_ellipse(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    color: Hsla,
    thickness: f32,
    fill_it: bool,
) {
    const SEGMENTS: usize = 48;
    let cx = f32::from(bounds.origin.x) + f32::from(bounds.size.width) / 2.0;
    let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0;
    let rx = f32::from(bounds.size.width) / 2.0;
    let ry = f32::from(bounds.size.height) / 2.0;
    if rx <= 0.5 || ry <= 0.5 {
        return;
    }
    let point_at = |i: usize| {
        let theta = i as f32 / SEGMENTS as f32 * std::f32::consts::TAU;
        point(px(cx + rx * theta.cos()), px(cy + ry * theta.sin()))
    };
    if fill_it {
        let mut path = PathBuilder::fill();
        path.move_to(point_at(0));
        for i in 1..=SEGMENTS {
            path.line_to(point_at(i));
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    } else {
        for i in 0..SEGMENTS {
            paint_segment(window, point_at(i), point_at(i + 1), thickness, color);
        }
    }
}

/// Parse `#RRGGBB` (or `#RGB`) into a GPUI colour, keeping `alpha`.
fn hex_to_hsla(hex: &str, alpha: f32) -> Hsla {
    let hex = hex.trim_start_matches('#');
    let parse = |s: &str| u8::from_str_radix(s, 16).unwrap_or(0);
    let (r, g, b) = match hex.len() {
        3 => (
            parse(&hex[0..1]) * 17,
            parse(&hex[1..2]) * 17,
            parse(&hex[2..3]) * 17,
        ),
        6 => (parse(&hex[0..2]), parse(&hex[2..4]), parse(&hex[4..6])),
        _ => (0, 0, 0),
    };
    Rgba {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: alpha.clamp(0.0, 1.0),
    }
    .into()
}

/// The pages a two-page spread shows for `cur_page`.
///
/// Returns `(left_page, Option<right_page>)`. Shared between the render
/// scheduler (`App::render_needed_pages`) and the painter below, which is the
/// whole point: the two used to compute the spread independently and disagree.
///
/// The scheduler requested `{cur, cur + 1}` while the painter showed
/// `{even, even + 1}` where `even` is the *even* page at or before `cur`. Be on
/// page 2 (`cur == 1`) in Single-page mode, switch to Two-Page, and the
/// scheduler requested pages 1 and 2 while the canvas painted pages 0 and 1.
/// Page 0 was never requested, never appeared in `rendering_pages`, and nothing
/// ever asked for it again -- so the left half sat on the "Rendering page…"
/// placeholder until you zoomed or changed layout.
pub fn two_page_spread_pages(
    cur_page: usize,
    total_pages: usize,
    standalone_cover: bool,
) -> (usize, Option<usize>) {
    if total_pages == 0 {
        return (0, None);
    }
    // A standalone cover page is shown alone; otherwise pages pair up on even
    // boundaries, exactly as a printed book does.
    if standalone_cover && cur_page == 0 {
        return (0, None);
    }
    let left = if standalone_cover {
        if cur_page % 2 == 1 {
            cur_page
        } else {
            cur_page.saturating_sub(1)
        }
    } else if cur_page.is_multiple_of(2) {
        cur_page
    } else {
        cur_page.saturating_sub(1)
    };

    let left = left.min(total_pages - 1);
    let right = left.checked_add(1).filter(|r| *r < total_pages);
    (left, right)
}

/// Layout of the virtualized Continuous-mode strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContinuousStripGeometry {
    /// First page index whose card is built (inclusive).
    pub first: usize,
    /// Last page index whose card is built (exclusive).
    pub last: usize,
    /// Height of the spacer above the first built card.
    pub top_spacer: Pixels,
    /// Height of the spacer below the last built card.
    pub bottom_spacer: Pixels,
    /// Height of one page slot: the card plus the gap beneath it.
    pub slot_height: Pixels,
}

/// Owned GPU dynamic texture for a rendered PDF page, freed deterministically
/// from Direct3D 11 VRAM when dropped.
pub struct PageTexture {
    pub tex: gpui_kit::DynamicTexture,
}

impl Drop for PageTexture {
    fn drop(&mut self) {
        self.tex.remove();
    }
}

/// Converts an RGBA pixel buffer (potentially with tiny-skia premultiplied alpha)
/// to BGRA format as expected by GPUI Direct3D 11 textures.
pub fn convert_rgba_to_bgra(data: &mut [u8]) {
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        let a = pixel[3];
        if a > 0 && a < 255 {
            let alpha = a as f32 / 255.0;
            pixel[0] = ((pixel[0] as f32 / alpha).min(255.0)) as u8;
            pixel[1] = ((pixel[1] as f32 / alpha).min(255.0)) as u8;
            pixel[2] = ((pixel[2] as f32 / alpha).min(255.0)) as u8;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PendingSelectionAction {
    SelectAll { page_idx: usize },
    SelectWord { page_idx: usize, x: f32, y: f32 },
    SelectLine { page_idx: usize, x: f32, y: f32 },
}

#[derive(Clone)]
pub struct DocumentViewport {
    pub zoom: f32,
    pub rotation: u16,
    pub current_page: usize,
    pub total_pages: usize,
    pub page_width: f32,
    pub page_height: f32,
    pub layout_mode: PageLayoutMode,
    pub standalone_cover: bool,
    pub is_selecting: bool,
    pub selection_page: Option<usize>,
    pub selection_start: Option<Point<Pixels>>,
    pub selection_end: Option<Point<Pixels>>,
    /// Anchor points `(start, end)` of the active/committed selection in
    /// *unrotated* top-down PDF point coordinates relative to `selection_page`.
    ///
    /// Keeping selection endpoints in page space prevents scroll, zoom, and
    /// rotation changes from shifting highlights off the selected text.
    pub selection_page_range: Option<((f32, f32), (f32, f32))>,
    /// Deferred selection request waiting for cold `text_cache` population.
    pub pending_selection: Option<PendingSelectionAction>,
    /// Active in-progress freehand ink stroke: `(page_idx, unrotated_points, color_hex)`.
    #[allow(clippy::type_complexity)]
    pub ink_stroke: Option<(usize, Vec<(f32, f32)>, String)>,
    pub selected_text: Option<String>,
    pub text_cache: std::collections::HashMap<usize, std::sync::Arc<Vec<crate::models::TextItem>>>,
    pub rendered_pages: std::collections::HashMap<usize, std::sync::Arc<RenderImage>>,
    pub dynamic_pages: std::collections::HashMap<usize, std::sync::Arc<PageTexture>>,
    pub rendered_zoom: std::collections::HashMap<usize, f32>,
    pub failed_pages: std::collections::HashSet<usize>,
    pub scroll_handle: ScrollHandle,
    pub page_origins:
        std::sync::Arc<std::sync::RwLock<std::collections::HashMap<usize, Point<Pixels>>>>,
    pub highlight_color: Option<Hsla>,
    pub annotations: Vec<crate::models::Annotation>,
    /// `annotations` grouped by page, so painting a page is O(annotations on
    /// that page) instead of a full scan of every annotation.
    pub annotations_by_page: std::collections::HashMap<usize, Vec<crate::models::Annotation>>,
    /// The same data as `annotations_by_page`, pre-shared for paint closures so
    /// a frame does not have to deep-copy every annotation on every card.
    pub annotations_arc:
        std::collections::HashMap<usize, std::sync::Arc<Vec<crate::models::Annotation>>>,
    #[allow(clippy::type_complexity)]
    pub search_highlights:
        std::collections::HashMap<usize, std::sync::Arc<Vec<(f32, f32, f32, f32)>>>,
    /// `/Rotate` per page, in degrees, from the document.
    ///
    /// Every overlay — annotations, search hits, text selection — is stored in
    /// *unrotated* document space, while the rendered bitmap already has this
    /// rotation baked in. Painting needs it to map between the two.
    pub page_rotations: std::collections::HashMap<usize, i32>,
    /// Unrotated size of each page, in points, keyed by page index.
    ///
    /// A single `page_width`/`page_height` cannot describe a mixed-size
    /// document: every card was drawn at the widest page's width and the first
    /// page's height, so a landscape page in a portrait document was stretched
    /// and every overlay on it was misplaced. Pages missing from this map fall
    /// back to the document-wide values.
    pub page_sizes: std::collections::HashMap<usize, (f32, f32)>,
    /// Vertical wheel delta banked while the view is pinned against a page
    /// edge, so a precision touchpad's sub-threshold notches still add up to a
    /// page turn. Cleared whenever a delta is consumed by real scrolling,
    /// whenever the page changes, and when a turn is taken.
    pub wheel_residual_y: f32,
    /// Presentation mode: black surround and no padding around the page.
    pub presentation: bool,
}

impl Default for DocumentViewport {
    fn default() -> Self {
        Self::new()
    }
}

impl DocumentViewport {
    pub fn new() -> Self {
        Self {
            zoom: 1.0,
            rotation: 0,
            current_page: 0,
            total_pages: 1,
            page_width: 595.0,  // Standard A4 width in pt
            page_height: 842.0, // Standard A4 height in pt
            layout_mode: PageLayoutMode::Continuous,
            standalone_cover: false,
            is_selecting: false,
            selection_page: None,
            selection_start: None,
            selection_end: None,
            selection_page_range: None,
            pending_selection: None,
            ink_stroke: None,
            selected_text: None,
            text_cache: std::collections::HashMap::new(),
            rendered_pages: std::collections::HashMap::new(),
            dynamic_pages: std::collections::HashMap::new(),
            rendered_zoom: std::collections::HashMap::new(),
            scroll_handle: ScrollHandle::new(),
            page_origins: std::sync::Arc::new(std::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            highlight_color: None,
            page_rotations: std::collections::HashMap::new(),
            page_sizes: std::collections::HashMap::new(),
            wheel_residual_y: 0.0,
            presentation: false,
            annotations: Vec::new(),
            annotations_by_page: std::collections::HashMap::new(),
            annotations_arc: std::collections::HashMap::new(),
            search_highlights: std::collections::HashMap::new(),
            failed_pages: std::collections::HashSet::new(),
        }
    }

    /// Clear active and committed selection state.
    pub fn clear_selection(&mut self) {
        self.is_selecting = false;
        self.selection_page = None;
        self.selection_start = None;
        self.selection_end = None;
        self.selection_page_range = None;
        self.pending_selection = None;
        self.ink_stroke = None;
        self.selected_text = None;
    }

    /// Map a window position into unrotated top-down PDF point coordinates
    /// relative to `page_idx`, or `None` if its painted origin is unknown.
    pub fn window_point_to_overlay(
        &self,
        page_idx: usize,
        pos: Point<Pixels>,
    ) -> Option<(f32, f32)> {
        let origin = self
            .page_origins
            .read()
            .ok()
            .and_then(|m| m.get(&page_idx).copied())?;
        let zoom = if self.zoom.is_finite() && self.zoom > 0.01 {
            self.zoom
        } else {
            1.0
        };
        let bx = ((pos.x - origin.x) / px(1.0)) / zoom;
        let by = ((pos.y - origin.y) / px(1.0)) / zoom;
        let (unrotated_w, unrotated_h) = self.page_unrotated_size(page_idx);
        let rotation = self.effective_rotation(page_idx);
        Some(rotated_point_to_overlay_space(
            bx,
            by,
            unrotated_w,
            unrotated_h,
            rotation,
        ))
    }

    /// Map an unrotated top-down PDF point on `page_idx` back into window
    /// coordinates using the last painted page origin.
    pub fn overlay_point_to_window(
        &self,
        page_idx: usize,
        x: f32,
        y: f32,
    ) -> Option<Point<Pixels>> {
        let origin = self
            .page_origins
            .read()
            .ok()
            .and_then(|m| m.get(&page_idx).copied())?;
        let zoom = if self.zoom.is_finite() && self.zoom > 0.01 {
            self.zoom
        } else {
            1.0
        };
        let (unrotated_w, unrotated_h) = self.page_unrotated_size(page_idx);
        let rotation = self.effective_rotation(page_idx);
        let (rx, ry) = overlay_point_in_rotated_space(x, y, unrotated_w, unrotated_h, rotation);
        Some(Point::new(
            origin.x + px(rx * zoom),
            origin.y + px(ry * zoom),
        ))
    }

    /// Drop every piece of per-document state so a new document never inherits
    /// the previous one's pages, annotations, text layer, search hits, cached
    /// page origins or scroll position.
    ///
    /// `rendered_pages` and `rendered_zoom` MUST be cleared together: a zoom
    /// entry without its image (or vice versa) makes `request_render_page`
    /// skip the page forever, leaving it stuck on the "Rendering page..."
    /// placeholder.
    pub fn reset_for_document(&mut self) {
        self.current_page = 0;
        self.clear_selection();
        self.rendered_pages.clear();
        self.dynamic_pages.clear();
        self.rendered_zoom.clear();
        self.failed_pages.clear();
        self.text_cache.clear();
        self.search_highlights.clear();
        self.annotations.clear();
        self.annotations_by_page.clear();
        self.annotations_arc.clear();
        self.page_rotations.clear();
        self.page_sizes.clear();
        self.wheel_residual_y = 0.0;
        if let Ok(mut origins) = self.page_origins.write() {
            origins.clear();
        }
        self.scroll_handle.set_offset(Point::default());
    }

    /// Record each page's own unrotated size, so a mixed-size document is laid
    /// out page by page instead of being forced to one shape.
    ///
    /// `page_width`/`page_height` stay as the fallback for a page with no
    /// entry (and for the pre-open estimate), but every sizing and overlay
    /// calculation now asks for the page it is drawing.
    pub fn set_page_sizes(&mut self, pages: &[crate::models::PageInfo]) {
        self.page_sizes.clear();
        let mut max_w: f32 = 0.0;
        let mut max_h: f32 = 0.0;
        for (idx, page) in pages.iter().enumerate() {
            if page.width > 0.0 && page.height > 0.0 {
                self.page_sizes.insert(idx, (page.width, page.height));
                max_w = max_w.max(page.width);
                max_h = max_h.max(page.height);
            }
        }
        if max_w > 0.0 {
            self.page_width = max_w;
        }
        if max_h > 0.0 {
            self.page_height = max_h;
        }
    }

    /// Unrotated size of page `page_idx`, falling back to the document-wide
    /// values when the engine has not reported that page yet.
    pub fn page_unrotated_size(&self, page_idx: usize) -> (f32, f32) {
        self.page_sizes
            .get(&page_idx)
            .copied()
            .unwrap_or((self.page_width, self.page_height))
    }

    /// Total rotation applied to page `page_idx`'s rendered bitmap: the
    /// document's own `/Rotate` plus whatever the user has applied on top.
    pub fn effective_rotation(&self, page_idx: usize) -> i32 {
        let page_rotate = self.page_rotations.get(&page_idx).copied().unwrap_or(0);
        (page_rotate + self.rotation as i32).rem_euclid(360) / 90 * 90
    }

    /// Force a re-render of every visible page (zoom, rotation or render
    /// filter changed). Clears the image cache *and* its companion zoom map so
    /// the next `request_render_page` actually issues a command.
    pub fn invalidate_rendered_pages(&mut self) {
        self.rendered_pages.clear();
        self.dynamic_pages.clear();
        self.rendered_zoom.clear();
        self.failed_pages.clear();
    }

    /// Page-slot pitch in Continuous mode: one card height plus the gap that
    /// follows it. Every scroll calculation must use this same value.
    ///
    /// The strip uses one uniform slot per page, so the slot has to be as tall
    /// as the **tallest** card in the document: a quarter-turned card is as tall
    /// as the page is *wide*, and `/Rotate` is per page, so a document can mix
    /// portrait and landscape cards. Extra slack under a shorter card is just
    /// padding inside its own slot. Picking any single page's height instead
    /// would make the layout disagree with `page_top_in_content` and leave the
    /// bottom of the strip unreachable, which is exactly what the sidebar's
    /// thumbnail strip did.
    pub fn continuous_item_height(&self) -> Pixels {
        // The slot must fit the tallest card in the document. Sizes come from
        // `page_sizes` (mixed-size documents) and rotations from the sparse
        // rotation map, so both are scanned.
        let mut card_h = self.page_display_height(0);
        for &page_idx in self.page_rotations.keys() {
            card_h = card_h.max(self.page_display_height(page_idx));
        }
        for &page_idx in self.page_sizes.keys() {
            card_h = card_h.max(self.page_display_height(page_idx));
        }
        px(card_h * self.zoom) + px(CANVAS_PAGE_GAP)
    }

    /// Display (post-rotation) extents of page `page_idx`, in points.
    ///
    /// `page_width`/`page_height` are the *unrotated* extents — the engine
    /// reports them that way and the overlay transform depends on it. The
    /// rendered bitmap, though, is turned by the page's `/Rotate` plus the
    /// user's view rotation, so a quarter turn swaps the axes.
    ///
    /// Every sizing decision goes through here: the card box in
    /// `render_page_card` and the slot pitch in `continuous_item_height`. This
    /// rule used to be written out three times, and the layout, the overlay
    /// transform and the scroll maths each drifted on their own.
    pub fn display_size(&self, page_idx: usize) -> (f32, f32) {
        let (w, h) = self.page_unrotated_size(page_idx);
        if matches!(self.effective_rotation(page_idx), 90 | 270) {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// Display (post-rotation) height of page `page_idx`, in points.
    /// See [`Self::display_size`].
    pub fn page_display_height(&self, page_idx: usize) -> f32 {
        self.display_size(page_idx).1
    }

    /// Absolute content-space Y of page `page_idx`'s top edge.
    ///
    /// Single source of truth for "where is page N on screen", shared by the
    /// scroll maths and the virtualized layout. If those two ever disagree the
    /// canvas scrolls to the wrong page and the built card window drifts out of
    /// sync with the viewport.
    pub fn page_top_in_content(&self, page_idx: usize) -> Pixels {
        px(CANVAS_PADDING_Y) + self.continuous_item_height() * page_idx as f32
    }

    /// Layout for the virtualized Continuous-mode strip.
    ///
    /// Each built slot is exactly `slot_height` tall and holds a page card
    /// top-aligned, so the gap beneath a card is the slack in its own slot.
    /// That is what makes `page_top_in_content` exact — the scroll container
    /// must therefore carry **no** vertical padding and **no** flex gap, or the
    /// two get double-counted and every card sits a further
    /// `CANVAS_PADDING_Y + CANVAS_PAGE_GAP` below where the scroll maths thinks
    /// it is. That drift is what made continuous scrolling skip pages and left
    /// the last page unreachable at full scroll.
    pub fn continuous_strip_geometry(&self, total: usize) -> ContinuousStripGeometry {
        let slot_height = self.continuous_item_height();
        if total == 0 {
            return ContinuousStripGeometry {
                first: 0,
                last: 0,
                top_spacer: px(0.0),
                bottom_spacer: px(0.0),
                slot_height,
            };
        }
        let window = self.visible_card_window(total);
        ContinuousStripGeometry {
            first: window.start,
            last: window.end,
            top_spacer: self.page_top_in_content(window.start),
            bottom_spacer: px(CANVAS_PADDING_Y) + slot_height * (total - window.end) as f32,
            slot_height,
        }
    }

    pub fn scroll_to_page(&mut self, page_idx: usize) {
        let total = self.total_pages;
        if total == 0 {
            return;
        }
        let target_page = page_idx.min(total.saturating_sub(1));
        self.current_page = target_page;
        // A new page is a new scroll context; never carry a part-banked turn
        // across it.
        self.wheel_residual_y = 0.0;

        match self.layout_mode {
            PageLayoutMode::Continuous => {
                let target_y = -self.page_top_in_content(target_page);
                self.scroll_handle.set_offset(Point::new(px(0.0), target_y));
            }
            PageLayoutMode::SinglePage | PageLayoutMode::TwoPageSpread => {
                self.scroll_handle.set_offset(Point::default());
            }
        }
    }

    /// How much vertical wheel delta (in points) must accumulate before the
    /// view turns a page. A single notch this big turns immediately, a bigger
    /// one turns once, and anything smaller banks toward the threshold.
    pub const WHEEL_PAGE_TURN_THRESHOLD: f32 = 5.0;

    /// Bank one vertical wheel delta while the view is pinned at a page edge.
    ///
    /// `delta_y` is the raw wheel delta; negative scrolls down, i.e. toward the
    /// next page. Returns `Some(-1)` to turn to the previous page, `Some(1)`
    /// for the next, or `None` while the banked total is still short of a full
    /// notch.
    ///
    /// The threshold is applied to the *accumulated* delta, not to a single
    /// event. Precision touchpads send 1–3 px notches, so the old single-event
    /// `> 5px` test discarded every one of them: at a page edge, or on any page
    /// short enough to fit the viewport, scrolling could not turn the page at
    /// all.
    pub fn bank_wheel_delta_at_edge(
        &mut self,
        delta_y: f32,
        can_turn_prev: bool,
        can_turn_next: bool,
    ) -> Option<i32> {
        self.wheel_residual_y += delta_y;
        if self.wheel_residual_y <= -Self::WHEEL_PAGE_TURN_THRESHOLD && can_turn_next {
            self.wheel_residual_y = 0.0;
            return Some(1);
        }
        if self.wheel_residual_y >= Self::WHEEL_PAGE_TURN_THRESHOLD && can_turn_prev {
            self.wheel_residual_y = 0.0;
            return Some(-1);
        }
        // Cap while a turn is impossible, so a long scroll pressed against the
        // first or last page does not bank several notches and then turn the
        // page the instant one becomes available.
        self.wheel_residual_y = self.wheel_residual_y.clamp(
            -Self::WHEEL_PAGE_TURN_THRESHOLD,
            Self::WHEEL_PAGE_TURN_THRESHOLD,
        );
        None
    }

    pub fn calculate_visible_page_continuous(&self) -> usize {
        let total = self.total_pages;
        if total == 0 {
            return 0;
        }
        let item_h = self.continuous_item_height().max(px(1.0));
        let scrolled_px = (-self.scroll_handle.offset().y).max(px(0.0));
        // Invert `page_top_in_content`: page N occupies
        // `[PADDING + N*item, PADDING + (N+1)*item)`, so the page at the
        // viewport's top edge is `floor((scrolled - PADDING) / item)`. Using
        // `+ PADDING` added a whole extra page once the slot was short enough
        // (`item <= 2*PADDING`): `scroll_to_page(N)` then read back as `N + 1`.
        let visible_page = ((scrolled_px - px(CANVAS_PADDING_Y)) / item_h)
            .floor()
            .max(0.0) as usize;
        visible_page.min(total.saturating_sub(1))
    }

    /// Half-open range of page indices whose element subtrees should be built
    /// in Continuous mode.
    ///
    /// The window is derived from the live scroll offset (GPUI sets `max_offset`
    /// to `content_size - bounds` on every prepaint, so
    /// `content_size - max_offset` is the viewport height) and is *always*
    /// capped at [`MAX_CARD_WINDOW`] pages. The cap matters: before the first
    /// layout pass `max_offset` is zero, which would make the derived viewport
    /// height equal the whole document and reintroduce the O(total_pages)
    /// build this function exists to avoid.
    ///
    /// The window always contains `current_page`, which is the page the engine
    /// rasterizes.
    pub fn visible_card_window(&self, total: usize) -> Range<usize> {
        if total == 0 {
            return 0..0;
        }
        let anchor = self.current_page.min(total - 1);

        let item_h = self.continuous_item_height();
        if item_h <= px(1.0) {
            return Self::window_around(anchor, total, MAX_CARD_WINDOW);
        }

        // The *real* page count feeds the content height: `max_offset` is
        // `content_size - bounds`, so a clamped page count here would report a
        // viewport a fraction of the actual size and cut the overscan short.
        let content_h = self.page_top_in_content(total) - px(CANVAS_PAGE_GAP);
        let viewport_h = (content_h - self.scroll_handle.max_offset().y).max(px(0.0));
        let scrolled = (-self.scroll_handle.offset().y).max(px(0.0));
        // One viewport of overscan each way keeps cards built ahead of the
        // scroll direction, so fast scrolling never lands on an unbuilt page.
        let overscan = viewport_h + px(96.0);

        let first_px = (scrolled - overscan).max(px(0.0));
        let last_px = scrolled + viewport_h + overscan;

        let derived_start =
            ((first_px / item_h).floor().max(0.0) as usize).min(total.saturating_sub(1));
        let derived_end =
            ((((last_px + item_h) / item_h).ceil() as usize).min(total)).max(derived_start + 1);

        let start = derived_start.min(anchor);
        let end = derived_end.max(anchor + 1);
        if end - start <= MAX_CARD_WINDOW {
            return start..end;
        }
        // Too wide (or, before the first layout, "everything"): fall back to a
        // window centred on the page the engine is actually rendering.
        Self::window_around(anchor, total, MAX_CARD_WINDOW)
    }

    /// At most `count` pages containing `anchor`, biased to put equal amounts
    /// of context on either side. Clamped to `total`.
    fn window_around(anchor: usize, total: usize, count: usize) -> Range<usize> {
        if total <= count {
            return 0..total;
        }
        let room_before = anchor.min(count / 2);
        let room_after = (total - anchor - 1).min(count - 1 - room_before);
        let start = anchor - room_before;
        let end = (anchor + 1 + room_after).min(total);
        start..end
    }

    /// Annotations for `page_idx`, borrowed rather than cloned.
    ///
    /// The per-page `filter(..).cloned()` this replaces was O(total_pages ×
    /// total_annotations) string clones on every frame.
    pub fn annotations_on_page(&self, page_idx: usize) -> &[crate::models::Annotation] {
        self.annotations_by_page
            .get(&page_idx)
            .map_or(&[], Vec::as_slice)
    }

    /// Shared handle to a page's annotations, suitable for handing to a paint
    /// closure.
    ///
    /// Cloning the returned `Arc` is O(1); the previous code deep-copied the
    /// whole vector on every frame of every visible card.
    pub fn annotations_arc_by_page(
        &self,
        page_idx: usize,
    ) -> std::sync::Arc<Vec<crate::models::Annotation>> {
        self.annotations_arc
            .get(&page_idx)
            .cloned()
            .unwrap_or_else(|| std::sync::Arc::new(Vec::new()))
    }

    /// Shared handle to a page's search-hit rects.
    pub fn search_highlights_arc(
        &self,
        page_idx: usize,
    ) -> std::sync::Arc<Vec<(f32, f32, f32, f32)>> {
        self.search_highlights
            .get(&page_idx)
            .cloned()
            .unwrap_or_else(|| std::sync::Arc::new(Vec::new()))
    }

    /// Rebuild `annotations_by_page` from `annotations`. Call after any change
    /// to the annotation list.
    pub fn reindex_annotations(&mut self) {
        self.annotations_by_page.clear();
        self.annotations_arc.clear();
        for ann in &self.annotations {
            self.annotations_by_page
                .entry(ann.page)
                .or_default()
                .push(ann.clone());
        }
        // Rebuild the shared handles alongside, so paint closures can grab an
        // `Arc` instead of copying.
        self.annotations_arc = self
            .annotations_by_page
            .iter()
            .map(|(page, v)| (*page, std::sync::Arc::new(v.clone())))
            .collect();
    }

    fn render_page_card<V: 'static>(
        &self,
        cx: &mut Context<V>,
        page_idx: usize,
        on_drag_start: impl Fn(&mut V, usize, Point<Pixels>, usize, &mut Window, &mut Context<V>)
        + 'static
        + Copy,
        on_drag_move: impl Fn(
            &mut V,
            usize,
            Point<Pixels>,
            Option<MouseButton>,
            &mut Window,
            &mut Context<V>,
        )
        + 'static
        + Copy,
        on_drag_end: impl Fn(&mut V, usize, Point<Pixels>, &mut Window, &mut Context<V>)
        + 'static
        + Copy,
    ) -> AnyElement {
        let primary = cx.theme().primary;
        let border = cx.theme().border;
        let muted_fg = cx.theme().muted_foreground;
        // The bitmap the engine produces already has the page's `/Rotate` plus
        // the user's view rotation applied, so its dimensions are swapped for
        // 90/270. Sizing the card with the unrotated extents left the image
        // letterboxed inside a wrongly-shaped card, and every overlay misplaced.
        // `display_size` is the same rule the slot pitch uses.
        let page_rotation = self.effective_rotation(page_idx);
        let (card_w, card_h) = self.display_size(page_idx);
        let scaled_w = px(card_w * self.zoom);
        let scaled_h = px(card_h * self.zoom);
        let is_active = page_idx == self.current_page;
        let total = self.total_pages;

        let down_listener = cx.listener(move |v, event: &MouseDownEvent, w, cx| {
            on_drag_start(v, page_idx, event.position, event.click_count, w, cx);
        });
        let up_listener = cx.listener(move |v, event: &MouseUpEvent, w, cx| {
            on_drag_end(v, page_idx, event.position, w, cx);
        });

        let is_sel_page = self.selection_page == Some(page_idx);
        let sel_start = self.selection_start;
        let sel_end = self.selection_end;
        let sel_page_range = self.selection_page_range;
        // `Arc`-share the per-page text layer and annotations instead of deep
        // cloning them (every `TextItem` and `AnnotationStyle` owns `String`s).
        // The paint closures below only read them.
        //
        // The cache now stores `Arc<Vec<..>>` directly. It previously stored a
        // plain `Vec` and the code did `get(..).cloned().map(Arc::new)` -- which
        // deep-copies every element and *then* wraps the copy, exactly
        // defeating the stated intent. Continuous mode builds up to
        // `MAX_CARD_WINDOW` cards and the text cache retains ~10 pages, so this
        // was up to ~21 full `Vec<TextItem>` clones (each element owning a
        // `String`) per frame, plus the annotation vectors.
        let text_items: Option<std::sync::Arc<Vec<crate::models::TextItem>>> =
            self.text_cache.get(&page_idx).cloned();
        let page_annotations: std::sync::Arc<Vec<crate::models::Annotation>> =
            self.annotations_arc_by_page(page_idx);
        let page_search_matches: std::sync::Arc<Vec<(f32, f32, f32, f32)>> =
            self.search_highlights_arc(page_idx);
        let page_origins = self.page_origins.clone();
        let zoom = self.zoom;
        let hl_color = self.highlight_color;
        let active_ink_stroke: Option<(Vec<(f32, f32)>, String)> = self
            .ink_stroke
            .as_ref()
            .filter(|(p, _, _)| *p == page_idx)
            .map(|(_, pts, color)| (pts.clone(), color.clone()));
        // Overlays are stored unrotated; the bitmap is not. See
        // `overlay_rect_in_rotated_space`.
        let overlay_rotation = page_rotation;
        let (unrotated_w, unrotated_h) = self.page_unrotated_size(page_idx);

        let selection_overlay = canvas(
            move |bounds, _, _| bounds,
            move |paint_bounds, card_bounds, window, _| {
                // Record the actual window origin of this page card for
                // coordinate mapping. Skip the write when it hasn't moved —
                // this runs in the paint phase for every visible card, every
                // frame, and a redundant RwLock write per card per frame is
                // pure overhead.
                if let Ok(mut origins) = page_origins.write()
                    && origins.get(&page_idx) != Some(&paint_bounds.origin)
                {
                    origins.insert(page_idx, paint_bounds.origin);
                }

                // 0. Paint search matches on this page (PDF paper is white raster
                // content, so use an explicit light yellow highlight).
                let search_fill = hsla(48.0 / 360.0, 1.0, 0.55, 0.45);
                for (mx, my, mw, mh) in page_search_matches.iter() {
                    let (mx, my, mw, mh) = overlay_rect_in_rotated_space(
                        *mx,
                        *my,
                        *mw,
                        *mh,
                        unrotated_w,
                        unrotated_h,
                        overlay_rotation,
                    );
                    let quad = Bounds {
                        origin: Point::new(
                            card_bounds.origin.x + px(mx * zoom),
                            card_bounds.origin.y + px(my * zoom),
                        ),
                        size: Size {
                            width: px(mw * zoom),
                            height: px(mh * zoom),
                        },
                    };
                    let clipped = quad.intersect(&card_bounds);
                    if clipped.size.width > px(1.0) && clipped.size.height > px(1.0) {
                        window.paint_quad(fill(clipped, search_fill));
                    }
                }

                // 1. Paint saved permanent annotations on this page
                for ann in page_annotations.iter() {
                    // Lines and arrows carry their direction in the sign of
                    // `width`/`height`, so they are transformed as two points
                    // rather than as a normalised rect.
                    if let crate::models::AnnotationStyle::Line { color, thickness }
                    | crate::models::AnnotationStyle::Arrow { color, thickness } = &ann.style
                    {
                        let is_arrow =
                            matches!(ann.style, crate::models::AnnotationStyle::Arrow { .. });
                        let (x1, y1) = overlay_point_in_rotated_space(
                            ann.x,
                            ann.y,
                            unrotated_w,
                            unrotated_h,
                            overlay_rotation,
                        );
                        let (x2, y2) = overlay_point_in_rotated_space(
                            ann.x + ann.width,
                            ann.y + ann.height,
                            unrotated_w,
                            unrotated_h,
                            overlay_rotation,
                        );
                        let from = point(
                            card_bounds.origin.x + px(x1 * zoom),
                            card_bounds.origin.y + px(y1 * zoom),
                        );
                        let to = point(
                            card_bounds.origin.x + px(x2 * zoom),
                            card_bounds.origin.y + px(y2 * zoom),
                        );
                        let c = hex_to_hsla(color, 0.95);
                        paint_segment(window, from, to, *thickness * zoom, c);
                        if is_arrow {
                            // Arrowhead: a short triangle at the end point,
                            // oriented along the segment.
                            let (fx, fy) = (f32::from(to.x), f32::from(to.y));
                            let (dx, dy) = (fx - f32::from(from.x), fy - f32::from(from.y));
                            let len = (dx * dx + dy * dy).sqrt();
                            if len > 1.0 {
                                let size = (10.0 * zoom).clamp(4.0, 28.0);
                                let (ux, uy) = (dx / len, dy / len);
                                let (px_, py_) = (-uy, ux);
                                let tip = point(px(fx), px(fy));
                                let base = point(px(fx - ux * size), px(fy - uy * size));
                                let left = point(
                                    px(fx - ux * size + px_ * size * 0.45),
                                    px(fy - uy * size + py_ * size * 0.45),
                                );
                                let right = point(
                                    px(fx - ux * size - px_ * size * 0.45),
                                    px(fy - uy * size - py_ * size * 0.45),
                                );
                                let mut head = PathBuilder::fill();
                                head.move_to(tip);
                                head.line_to(left);
                                head.line_to(right);
                                head.line_to(base);
                                head.line_to(tip);
                                if let Ok(head) = head.build() {
                                    window.paint_path(head, c);
                                }
                            }
                        }
                        continue;
                    }

                    let (ax, ay, aw, ah) = overlay_rect_in_rotated_space(
                        ann.x,
                        ann.y,
                        ann.width,
                        ann.height,
                        unrotated_w,
                        unrotated_h,
                        overlay_rotation,
                    );
                    let ann_quad = Bounds {
                        origin: Point::new(
                            card_bounds.origin.x + px(ax * zoom),
                            card_bounds.origin.y + px(ay * zoom),
                        ),
                        size: Size {
                            width: px(aw * zoom),
                            height: px(ah * zoom),
                        },
                    };
                    let clipped_ann = ann_quad.intersect(&card_bounds);
                    if clipped_ann.size.width <= px(1.0) || clipped_ann.size.height <= px(1.0) {
                        continue;
                    }
                    match &ann.style {
                        crate::models::AnnotationStyle::Highlight { color } => {
                            window.paint_quad(fill(clipped_ann, hex_to_hsla(color, 0.45)));
                        }
                        crate::models::AnnotationStyle::Underline { color } => {
                            // A rule along the bottom edge, which is what an
                            // underline is — not a diagonal line through the box.
                            let t = (1.5 * zoom).max(1.0);
                            window.paint_quad(fill(
                                Bounds {
                                    origin: Point::new(
                                        clipped_ann.origin.x,
                                        clipped_ann.origin.y + clipped_ann.size.height - px(t),
                                    ),
                                    size: Size {
                                        width: clipped_ann.size.width,
                                        height: px(t),
                                    },
                                },
                                hex_to_hsla(color, 0.95),
                            ));
                        }
                        crate::models::AnnotationStyle::Strikeout { color } => {
                            let t = (1.5 * zoom).max(1.0);
                            window.paint_quad(fill(
                                Bounds {
                                    origin: Point::new(
                                        clipped_ann.origin.x,
                                        clipped_ann.origin.y + clipped_ann.size.height / 2.0,
                                    ),
                                    size: Size {
                                        width: clipped_ann.size.width,
                                        height: px(t),
                                    },
                                },
                                hex_to_hsla(color, 0.95),
                            ));
                        }
                        crate::models::AnnotationStyle::Redact { color } => {
                            window.paint_quad(fill(clipped_ann, hex_to_hsla(color, 0.98)));
                        }
                        crate::models::AnnotationStyle::Rectangle {
                            color,
                            thickness,
                            fill: filled,
                        } => {
                            let stroke_c = hex_to_hsla(color, 0.9);
                            let t = (thickness * zoom).max(1.0);
                            if *filled {
                                window.paint_quad(fill(clipped_ann, hex_to_hsla(color, 0.25)));
                            }
                            window.paint_quad(fill(
                                Bounds {
                                    origin: clipped_ann.origin,
                                    size: Size {
                                        width: clipped_ann.size.width,
                                        height: px(t),
                                    },
                                },
                                stroke_c,
                            ));
                            window.paint_quad(fill(
                                Bounds {
                                    origin: Point::new(
                                        clipped_ann.origin.x,
                                        clipped_ann.origin.y + clipped_ann.size.height - px(t),
                                    ),
                                    size: Size {
                                        width: clipped_ann.size.width,
                                        height: px(t),
                                    },
                                },
                                stroke_c,
                            ));
                            window.paint_quad(fill(
                                Bounds {
                                    origin: clipped_ann.origin,
                                    size: Size {
                                        width: px(t),
                                        height: clipped_ann.size.height,
                                    },
                                },
                                stroke_c,
                            ));
                            window.paint_quad(fill(
                                Bounds {
                                    origin: Point::new(
                                        clipped_ann.origin.x + clipped_ann.size.width - px(t),
                                        clipped_ann.origin.y,
                                    ),
                                    size: Size {
                                        width: px(t),
                                        height: clipped_ann.size.height,
                                    },
                                },
                                stroke_c,
                            ));
                        }
                        crate::models::AnnotationStyle::Circle {
                            color,
                            thickness,
                            fill: filled,
                        } => {
                            paint_ellipse(
                                window,
                                clipped_ann,
                                hex_to_hsla(color, 0.9),
                                (*thickness * zoom).max(1.0),
                                *filled,
                            );
                        }
                        crate::models::AnnotationStyle::StickyNote { color, .. } => {
                            let note_b = Bounds {
                                origin: clipped_ann.origin,
                                size: Size {
                                    width: px(24.0),
                                    height: px(24.0),
                                },
                            };
                            window.paint_quad(fill(note_b, hex_to_hsla(color, 0.95)));
                        }
                        crate::models::AnnotationStyle::Text { color, .. } => {
                            window.paint_quad(fill(clipped_ann, hex_to_hsla(color, 0.18)));
                        }
                        crate::models::AnnotationStyle::Ink {
                            color,
                            thickness,
                            strokes,
                        } => {
                            let stroke_c = hex_to_hsla(color, 0.92);
                            let t = (*thickness * zoom).max(1.0);
                            for stroke in strokes {
                                for pair in stroke.windows(2) {
                                    let (rx1, ry1) = overlay_point_in_rotated_space(
                                        pair[0].0,
                                        pair[0].1,
                                        unrotated_w,
                                        unrotated_h,
                                        overlay_rotation,
                                    );
                                    let (rx2, ry2) = overlay_point_in_rotated_space(
                                        pair[1].0,
                                        pair[1].1,
                                        unrotated_w,
                                        unrotated_h,
                                        overlay_rotation,
                                    );
                                    let p1 = Point::new(
                                        card_bounds.origin.x + px(rx1 * zoom),
                                        card_bounds.origin.y + px(ry1 * zoom),
                                    );
                                    let p2 = Point::new(
                                        card_bounds.origin.x + px(rx2 * zoom),
                                        card_bounds.origin.y + px(ry2 * zoom),
                                    );
                                    paint_segment(window, p1, p2, t, stroke_c);
                                }
                            }
                        }
                        // Line/Arrow were handled above with their endpoints.
                        crate::models::AnnotationStyle::Line { .. }
                        | crate::models::AnnotationStyle::Arrow { .. } => {}
                    }
                }

                // Paint active in-progress freehand ink stroke
                if let Some((pts, color)) = &active_ink_stroke {
                    let stroke_c = hex_to_hsla(color, 0.92);
                    let t = (2.0 * zoom).max(1.0);
                    for pair in pts.windows(2) {
                        let (rx1, ry1) = overlay_point_in_rotated_space(
                            pair[0].0,
                            pair[0].1,
                            unrotated_w,
                            unrotated_h,
                            overlay_rotation,
                        );
                        let (rx2, ry2) = overlay_point_in_rotated_space(
                            pair[1].0,
                            pair[1].1,
                            unrotated_w,
                            unrotated_h,
                            overlay_rotation,
                        );
                        let p1 = Point::new(
                            card_bounds.origin.x + px(rx1 * zoom),
                            card_bounds.origin.y + px(ry1 * zoom),
                        );
                        let p2 = Point::new(
                            card_bounds.origin.x + px(rx2 * zoom),
                            card_bounds.origin.y + px(ry2 * zoom),
                        );
                        paint_segment(window, p1, p2, t, stroke_c);
                    }
                }

                // 2. Paint active selection and word-level text highlighting
                let resolved_selection = if !is_sel_page {
                    None
                } else {
                    // Convert selection box to page PDF point coordinates.
                    // `zoom` is clamped defensively: `f32::clamp` propagates
                    // NaN, and a NaN here would silently blank every selection
                    // and annotation coordinate.
                    let zoom = if zoom.is_finite() && zoom > 0.01 {
                        zoom
                    } else {
                        1.0
                    };
                    if let Some(((sx, sy), (ex, ey))) = sel_page_range {
                        let (rx1, ry1) = overlay_point_in_rotated_space(
                            sx,
                            sy,
                            unrotated_w,
                            unrotated_h,
                            overlay_rotation,
                        );
                        let (rx2, ry2) = overlay_point_in_rotated_space(
                            ex,
                            ey,
                            unrotated_w,
                            unrotated_h,
                            overlay_rotation,
                        );
                        let p1 = Point::new(
                            card_bounds.origin.x + px(rx1 * zoom),
                            card_bounds.origin.y + px(ry1 * zoom),
                        );
                        let p2 = Point::new(
                            card_bounds.origin.x + px(rx2 * zoom),
                            card_bounds.origin.y + px(ry2 * zoom),
                        );
                        Some(((sx, sy), (ex, ey), p1, p2, zoom))
                    } else if let (Some(start), Some(end)) = (sel_start, sel_end) {
                        let bx1 = ((start.x - card_bounds.origin.x) / px(1.0)) / zoom;
                        let by1 = ((start.y - card_bounds.origin.y) / px(1.0)) / zoom;
                        let bx2 = ((end.x - card_bounds.origin.x) / px(1.0)) / zoom;
                        let by2 = ((end.y - card_bounds.origin.y) / px(1.0)) / zoom;

                        let (sx, sy) = rotated_point_to_overlay_space(
                            bx1,
                            by1,
                            unrotated_w,
                            unrotated_h,
                            overlay_rotation,
                        );
                        let (ex, ey) = rotated_point_to_overlay_space(
                            bx2,
                            by2,
                            unrotated_w,
                            unrotated_h,
                            overlay_rotation,
                        );
                        Some(((sx, sy), (ex, ey), start, end, zoom))
                    } else {
                        None
                    }
                };
                if let Some(((sx, sy), (ex, ey), start, end, zoom)) = resolved_selection {
                    let sel_bounds = Bounds {
                        origin: Point::new(start.x.min(end.x), start.y.min(end.y)),
                        size: Size {
                            width: (start.x - end.x).abs(),
                            height: (start.y - end.y).abs(),
                        },
                    };
                    let clipped = sel_bounds.intersect(&card_bounds);

                    // PDF paper is white raster content regardless of app theme, so
                    // use a crisp light blue selection tint that always stays visible.
                    let word_fill =
                        hl_color.unwrap_or_else(|| hsla(212.0 / 360.0, 0.95, 0.62, 0.35));
                    let word_border = hl_color
                        .map(|c| c.opacity(0.8))
                        .unwrap_or_else(|| hsla(212.0 / 360.0, 0.90, 0.48, 0.65));

                    let mut matched_any_text = false;

                    if let Some(items) = &text_items {
                        let matched_items = select_text_items_in_range(items, sx, sy, ex, ey);
                        if !matched_items.is_empty() {
                            matched_any_text = true;
                            for item in &matched_items {
                                let (wx, wy, ww, wh) = overlay_rect_in_rotated_space(
                                    item.x,
                                    item.y,
                                    item.width,
                                    item.height,
                                    unrotated_w,
                                    unrotated_h,
                                    overlay_rotation,
                                );
                                let word_quad = Bounds {
                                    origin: Point::new(
                                        card_bounds.origin.x + px(wx * zoom),
                                        card_bounds.origin.y + px(wy * zoom),
                                    ),
                                    size: Size {
                                        width: px(ww * zoom),
                                        height: px(wh * zoom),
                                    },
                                };
                                let clipped_word = word_quad.intersect(&card_bounds);
                                if clipped_word.size.width > px(1.0)
                                    && clipped_word.size.height > px(1.0)
                                {
                                    window.paint_quad(fill(clipped_word, word_fill));
                                    window.paint_quad(outline(
                                        clipped_word,
                                        word_border,
                                        BorderStyle::Solid,
                                    ));
                                }
                            }
                        }
                    }

                    // Only paint the drag marquee quad when no text items matched
                    // (e.g. image-only PDFs or dragging across blank space). Once text
                    // matches, show only the per-item highlight quads like Acrobat/Chrome.
                    if !matched_any_text
                        && clipped.size.width > px(2.0)
                        && clipped.size.height > px(2.0)
                    {
                        let marquee_fill = word_fill.opacity(0.35);
                        window.paint_quad(fill(clipped, marquee_fill));
                        window.paint_quad(outline(clipped, word_border, BorderStyle::Solid));
                    }
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let card_content = if let Some(page_tex) = self.dynamic_pages.get(&page_idx).cloned() {
            gpui_kit::canvas(
                |_, _, _| (),
                move |bounds, _, window, _cx| {
                    let _ = window.paint_dynamic_texture(bounds, page_tex.tex);
                },
            )
            .w_full()
            .h_full()
            .into_any_element()
        } else if let Some(render_image) = self.rendered_pages.get(&page_idx) {
            img(render_image.clone())
                .w_full()
                .h_full()
                .into_any_element()
        } else {
            div()
                .size_full()
                .bg(gpui_kit::white())
                .flex()
                .flex_col()
                .justify_between()
                .p_8()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(format!("PDFbull Page {}", page_idx + 1))
                        .child(format!("{}/{}", page_idx + 1, total)),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .text_color(muted_fg)
                        .child(
                            // Static text, deliberately.
                            //
                            // This placeholder used to carry a `Spinner`, which is
                            // `Animation::repeat()` -- an animation that never
                            // ends and so requests a frame forever. In Continuous
                            // mode `visible_card_window` builds up to 48 cards
                            // while only the pages around the cursor are
                            // rasterized, so roughly 40 of them showed this
                            // placeholder. That put ~40 perpetual animations
                            // into the hot path: the window never idled, every
                            // frame rebuilt all 48 page cards, and the app became
                            // unresponsive to input -- including the wheel, so
                            // scrolling appeared dead.
                            div()
                                .text_sm()
                                .child(if self.failed_pages.contains(&page_idx) {
                                    "Unable to render page"
                                } else {
                                    "Rendering page…"
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child(format!("Page {}", page_idx + 1)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .justify_center()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(format!(
                            "{} × {} pt",
                            self.page_width.round() as u32,
                            self.page_height.round() as u32
                        )),
                )
                .into_any_element()
        };

        div()
            .id(SharedString::from(format!("canvas-page-{}", page_idx)))
            .w(scaled_w)
            .h(scaled_h)
            .relative()
            .bg(gpui_kit::white())
            .shadow_lg()
            .rounded_sm()
            .border_1()
            .border_color(if is_active { primary } else { border })
            .overflow_hidden()
            .cursor_text()
            .on_mouse_down(MouseButton::Left, down_listener)
            .on_mouse_move(cx.listener(move |v, event: &MouseMoveEvent, w, cx| {
                on_drag_move(v, page_idx, event.position, event.pressed_button, w, cx);
            }))
            .on_mouse_up(MouseButton::Left, up_listener)
            .child(card_content)
            .child(selection_overlay)
            .into_any_element()
    }

    pub fn render<V: 'static>(
        &self,
        cx: &mut Context<V>,
        on_drag_start: impl Fn(&mut V, usize, Point<Pixels>, usize, &mut Window, &mut Context<V>)
        + 'static
        + Copy,
        on_drag_move: impl Fn(
            &mut V,
            usize,
            Point<Pixels>,
            Option<MouseButton>,
            &mut Window,
            &mut Context<V>,
        )
        + 'static
        + Copy,
        on_drag_end: impl Fn(&mut V, usize, Point<Pixels>, &mut Window, &mut Context<V>)
        + 'static
        + Copy,
        on_scroll_wheel: impl Fn(&mut V, &ScrollEvent, &mut Window, &mut Context<V>) + 'static + Copy,
    ) -> AnyElement {
        let muted = if self.presentation {
            gpui_kit::black()
        } else {
            cx.theme().muted
        };
        let presentation = self.presentation;
        let cur_page = self.current_page;
        let total = self.total_pages.max(1);

        let scroll_listener = cx.listener(move |v, event: &ScrollEvent, w, cx| {
            on_scroll_wheel(v, event, w, cx);
        });

        // Container-level move/up listeners: these fire regardless of which child the
        // cursor is over, so a drag that started on page N and moves into the gap or
        // onto page M still updates selection_end and commits on release.
        // `on_mouse_up_out` catches releases outside the scroll viewport (e.g.
        // over sidebar, ribbon, status bar, or outside the window).
        let container_move_listener = cx.listener(move |v, event: &MouseMoveEvent, w, cx| {
            on_drag_move(v, 0, event.position, event.pressed_button, w, cx);
        });
        let container_up_listener = cx.listener(move |v, event: &MouseUpEvent, w, cx| {
            on_drag_end(v, 0, event.position, w, cx);
        });
        let container_up_out_listener = cx.listener(move |v, event: &MouseUpEvent, w, cx| {
            on_drag_end(v, 0, event.position, w, cx);
        });

        match self.layout_mode {
            PageLayoutMode::SinglePage => {
                let card = self.render_page_card(
                    cx,
                    cur_page.min(total - 1),
                    on_drag_start,
                    on_drag_move,
                    on_drag_end,
                );
                div()
                    .id("canvas-single-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .bg(muted)
                    .overflow_hidden()
                    .track_scroll(&self.scroll_handle)
                    .vertical_scrollbar(&self.scroll_handle)
                    .horizontal_scrollbar(&self.scroll_handle)
                    .on_scroll(scroll_listener)
                    .on_mouse_move(container_move_listener)
                    .on_mouse_up(MouseButton::Left, container_up_listener)
                    .on_mouse_up_out(MouseButton::Left, container_up_out_listener)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .min_w_full()
                            .min_h_full()
                            .when(!presentation, |el| el.py(px(CANVAS_PADDING_Y)))
                            .when(presentation, |el| el.justify_center())
                            .child(card),
                    )
                    .into_any_element()
            }
            PageLayoutMode::TwoPageSpread => {
                let (left_idx, right_idx) =
                    two_page_spread_pages(cur_page, total, self.standalone_cover);

                let left_card = self.render_page_card(
                    cx,
                    left_idx.min(total - 1),
                    on_drag_start,
                    on_drag_move,
                    on_drag_end,
                );
                let right_card = right_idx.map(|r_idx| {
                    self.render_page_card(
                        cx,
                        r_idx.min(total - 1),
                        on_drag_start,
                        on_drag_move,
                        on_drag_end,
                    )
                });

                div()
                    .id("canvas-twopage-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .bg(muted)
                    .overflow_hidden()
                    .track_scroll(&self.scroll_handle)
                    .vertical_scrollbar(&self.scroll_handle)
                    .horizontal_scrollbar(&self.scroll_handle)
                    .on_scroll(scroll_listener)
                    .on_mouse_move(container_move_listener)
                    .on_mouse_up(MouseButton::Left, container_up_listener)
                    .on_mouse_up_out(MouseButton::Left, container_up_out_listener)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .min_w_full()
                            .min_h_full()
                            .when(!presentation, |el| el.py(px(CANVAS_PADDING_Y)))
                            .when(presentation, |el| el.justify_center())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_center()
                                    .gap(px(CANVAS_PAGE_GAP))
                                    .child(left_card)
                                    .children(right_card),
                            ),
                    )
                    .into_any_element()
            }
            PageLayoutMode::Continuous => {
                // Virtualized: only build cards for the pages near the scroll
                // position, with spacers above and below so the total scrollable
                // height (and therefore the scrollbar) is unchanged. Building all
                // `total` cards every frame was O(total_pages) element subtrees
                // per frame and made large documents unusable.
                let strip = self.continuous_strip_geometry(total);

                // Each slot is `slot_height` tall and holds the card top-aligned;
                // the slack beneath it is the inter-page gap. Encoding the gap
                // here (rather than via `.gap_6()` on the container) is what
                // keeps `page_top_in_content` exact — see
                // `continuous_strip_geometry`.
                let slots: Vec<AnyElement> = (strip.first..strip.last)
                    .map(|idx| {
                        div()
                            .flex_none()
                            .h(strip.slot_height)
                            .child(self.render_page_card(
                                cx,
                                idx,
                                on_drag_start,
                                on_drag_move,
                                on_drag_end,
                            ))
                            .into_any_element()
                    })
                    .collect();

                div()
                    .id("canvas-continuous-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .bg(muted)
                    // `overflow_hidden` allows both vertical and horizontal scroll tracking.
                    // The app is the single owner of the scroll offset.
                    .overflow_hidden()
                    .track_scroll(&self.scroll_handle)
                    .vertical_scrollbar(&self.scroll_handle)
                    .horizontal_scrollbar(&self.scroll_handle)
                    .on_scroll(scroll_listener)
                    .on_mouse_move(container_move_listener)
                    .on_mouse_up(MouseButton::Left, container_up_listener)
                    .on_mouse_up_out(MouseButton::Left, container_up_out_listener)
                    .items_center()
                    // No `.py_8()` and no `.gap_6()`: both are already encoded
                    // in the spacers and slots above. Applying them here as well
                    // shifted every card down by CANVAS_PADDING_Y +
                    // CANVAS_PAGE_GAP relative to the scroll maths.
                    .when(strip.top_spacer > px(0.0), |this| {
                        this.child(div().flex_none().h(strip.top_spacer))
                    })
                    .children(slots)
                    .when(strip.bottom_spacer > px(0.0), |this| {
                        this.child(div().flex_none().h(strip.bottom_spacer))
                    })
                    .into_any_element()
            }
        }
    }
}
