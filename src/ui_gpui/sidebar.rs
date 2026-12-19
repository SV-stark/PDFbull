use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::scroll::{ScrollableElement, Scrollbar, ScrollbarMode};
use gpui_kit::component::tree::{TreeItem, TreeState, tree};
use gpui_kit::component::v_virtual_list;
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, IconName, Selectable as _, Sizable,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

fn build_bookmark_tree_items(bookmarks: &[crate::pdf_engine::Bookmark]) -> Vec<TreeItem> {
    let mut roots: Vec<TreeItem> = Vec::new();
    let mut stack: Vec<(usize, TreeItem)> = Vec::new();
    for (idx, bm) in bookmarks.iter().enumerate() {
        while let Some(&(top_depth, _)) = stack.last() {
            if top_depth < bm.depth {
                break;
            }
            let Some((_, finished)) = stack.pop() else {
                break;
            };
            if let Some(parent) = stack.last_mut() {
                let placeholder = TreeItem::new("", "");
                parent.1 = std::mem::replace(&mut parent.1, placeholder).child(finished);
            } else {
                roots.push(finished);
            }
        }
        let id = match (bm.page_index, bm.uri.as_deref()) {
            (Some(p), _) => SharedString::from(format!("bm:page:{p}:{idx}")),
            (None, Some(uri)) => SharedString::from(format!("bm:uri:{idx}:{uri}")),
            (None, None) => SharedString::from(format!("bm:hdr:{idx}")),
        };
        stack.push((bm.depth, TreeItem::new(id, bm.title.clone())));
    }
    while let Some((_, finished)) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            let placeholder = TreeItem::new("", "");
            parent.1 = std::mem::replace(&mut parent.1, placeholder).child(finished);
        } else {
            roots.push(finished);
        }
    }
    roots
}

/// Format a byte count the way a file manager does.
///
/// The sidebar used to print the raw count ("4194304 bytes"), which nobody can
/// compare at a glance. Unit-scaled so the values line up in the column.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [(u64, &str); 4] = [
        (1024 * 1024 * 1024, "GB"),
        (1024 * 1024, "MB"),
        (1024, "KB"),
        (1, "B"),
    ];
    for (scale, suffix) in UNITS {
        if bytes < scale {
            continue;
        }
        let value = bytes as f64 / scale as f64;
        return if scale == 1 {
            format!("{bytes} {suffix}")
        } else if value >= 100.0 {
            format!("{value:.0} {suffix}")
        } else if value >= 10.0 {
            format!("{value:.1} {suffix}")
        } else {
            format!("{value:.2} {suffix}")
        };
    }
    format!("{bytes} B")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarMode {
    #[default]
    Thumbnails,
    Bookmarks,
    Annotations,
    Search,
    Attachments,
    Layers,
    Links,
}

// ── Thumbnail strip geometry ────────────────────────────────────────────────
//
// The windowing maths maps a scroll offset to a page index and back, so the
// strip's *laid-out* pitch and the pitch the maths assumes must be the same
// number. They were not: `THUMB_STRIDE` was a hand-guessed 200px while a card
// actually measured `p_2 (16) + border (2) + image (160) + pt_1 (4) +
// label line box + gap (8)` — about 206px, because the label's height came
// from font metrics. The strip's real content therefore grew ~6px *per page*
// faster than the maths allowed.
//
// `thumbnail_window` derives the viewport as `assumed_content - max_offset`,
// and `max_offset` is computed from the *real* content size, so that
// subtraction yielded `true_viewport - (real - assumed)`. On a 500-page
// document the derived viewport was ~3000px too short, the built window ended
// far above the visible area, and scrolling the thumbnail panel showed blank
// space at the bottom — worse the more pages the document had.
//
// The fix is to make the numbers agree by construction rather than by
// coincidence: the card is given an explicit height derived from the stride,
// and the page number moves into an absolutely-positioned badge so no
// font-dependent box sits in the card's flow. See
// `thumbnail_content_height` and `thumbnail_top_in_content`, which are the
// single source of truth for both the layout and the maths.

/// Vertical pitch of one thumbnail card: the card plus the gap beneath it.
/// Every other value here is derived from this one.
const THUMB_STRIDE: f32 = 200.0;
/// Gap between thumbnail cards (`.gap_2()` = 0.5rem).
const THUMB_GAP: f32 = 8.0;
/// Exact card height. Fixed, so padding and font metrics cannot move it.
const THUMB_CARD_H: f32 = THUMB_STRIDE - THUMB_GAP;
/// Vertical inset above the first and below the last card.
///
/// Encoded in the spacer elements rather than applied as padding on the scroll
/// container: container padding is not part of any spacer's height, so leaving
/// it on the container made the strip 16px taller than the maths assumed.
const THUMB_PADDING: f32 = 8.0;
/// Pixels of thumbnail content to keep built above and below the viewport.
const THUMB_OVERSCAN: f32 = 400.0;
/// Hard cap on thumbnail cards built per frame, independent of layout state.
const MAX_THUMB_WINDOW: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub enum SidebarAction {
    ToggleOpen,
    SelectMode(SidebarMode),
    SelectPage(usize),
    QuickLookPage(usize),
    SearchQuery(String),
    ExecuteSearch,
    ClearSearch,
    SelectSearchResult(usize, f32, f32, f32, f32),
    DeleteAnnotation(u64),
    SelectBookmark(usize),
    /// Follow a link. For internal links this carries the target page and the
    /// declared view; for external ones it carries the URI to open.
    FollowLink(crate::models::LinkDestinationInfo),
    ToggleLayer(usize, bool),
}

#[derive(Clone)]
pub struct SidebarState {
    pub is_open: bool,
    pub mode: SidebarMode,
    pub width: f32,
    pub thumbnails: std::collections::HashMap<usize, std::sync::Arc<RenderImage>>,
    /// Scroll position of the thumbnail strip, so the visible window can follow
    /// it. `overflow_y_scrollbar()` creates its own private handle, which the
    /// windowing maths could not read.
    pub thumb_scroll: ScrollHandle,
    pub search_query: String,
    /// Backing editor for the search box. `None` outside a live GPUI context
    /// (see [`SidebarState::new_for_test`]). The panel previously had no input
    /// at all, so `search_query` was never set from the UI and in-document
    /// search was unreachable.
    pub search_input: Option<Entity<InputState>>,
    pub search_results: Vec<crate::models::SearchResultItem>,
    pub is_searching: bool,
    pub bookmarks: Vec<crate::pdf_engine::Bookmark>,
    pub bookmark_tree: Option<Entity<TreeState>>,
    pub attachments: Vec<crate::models::AttachmentInfo>,
    pub layers: Vec<crate::models::LayerInfo>,
    /// Every link annotation in the document, with resolved destinations.
    /// Populated by `PdfCommand::GetLinkDestinations` when a document opens.
    pub links: Vec<crate::models::LinkDestinationInfo>,
}

/// Total laid-out height of the thumbnail strip for `total_pages` pages.
///
/// Single source of truth, shared by the spacer elements that build the strip
/// and by the scroll maths that decides which cards to build. The two drifting
/// apart is what produced blank space at the bottom of the panel.
///
/// The `total_pages - 1` (not `total_pages`) is deliberate: the gap belongs
/// *between* cards, so `n` cards with `n - 1` gaps measure
/// `n * card + (n - 1) * gap`.
fn thumbnail_content_height(total_pages: usize) -> f32 {
    if total_pages == 0 {
        return 0.0;
    }
    2.0 * THUMB_PADDING + THUMB_STRIDE * (total_pages - 1) as f32 + THUMB_CARD_H
}

/// Content-space Y of page `page_idx`'s top edge — the exact inverse of the
/// arithmetic in `thumbnail_window`.
fn thumbnail_top_in_content(page_idx: usize) -> f32 {
    THUMB_PADDING + THUMB_STRIDE * page_idx as f32
}

impl SidebarState {
    /// Build the sidebar. The search editor must be created from the *owner's*
    /// entity scope (an `InputState` needs its own `Context`), so `owner` is
    /// the `Context` of whichever entity embeds this state — `SidebarState` is
    /// plain data, not an `Entity` of its own.
    pub fn new<O: 'static>(window: &mut Window, owner: &mut Context<O>) -> Self {
        Self {
            search_input: Some(owner.new(|cx| InputState::new(window, cx))),
            bookmark_tree: Some(owner.new(|cx| TreeState::new(cx))),
            ..Self::new_for_test()
        }
    }

    /// Build a sidebar with no editor attached, for tests and for any context
    /// that has no window to create an `InputState` in. The search panel renders
    /// without its input field in that case.
    pub fn new_for_test() -> Self {
        Self {
            is_open: true,
            mode: SidebarMode::Thumbnails,
            width: 250.0,
            thumbnails: std::collections::HashMap::new(),
            thumb_scroll: ScrollHandle::new(),
            search_query: String::new(),
            search_input: None,
            search_results: Vec::new(),
            is_searching: false,
            bookmarks: Vec::new(),
            bookmark_tree: None,
            attachments: Vec::new(),
            layers: Vec::new(),
            links: Vec::new(),
        }
    }

    pub fn set_bookmarks(&mut self, bookmarks: Vec<crate::pdf_engine::Bookmark>, cx: &mut App) {
        self.bookmarks = bookmarks;
        if let Some(tree_state) = self.bookmark_tree.clone() {
            let tree_items = build_bookmark_tree_items(&self.bookmarks);
            tree_state.update(cx, |state, cx| {
                state.set_items(tree_items, cx);
            });
        }
    }

    /// Clear bookmarks and reset the hierarchical tree.
    pub fn clear_bookmarks(&mut self, cx: &mut App) {
        self.bookmarks.clear();
        if let Some(tree_state) = self.bookmark_tree.clone() {
            tree_state.update(cx, |state, cx| {
                state.set_items(Vec::<TreeItem>::new(), cx);
            });
        }
    }

    /// Mirror the editor's contents into `search_query`.
    ///
    /// Called from the owner's `InputEvent::Change` subscription. The old panel
    /// had no input at all, so `search_query` stayed permanently empty and
    /// `execute_search` always short-circuited.
    pub fn on_search_input_changed(&mut self, cx: &mut gpui_kit::App) {
        if let Some(input) = &self.search_input {
            self.search_query = input.read(cx).value().to_string();
        }
    }

    /// Clear the query in both the editor and the mirror string.
    pub fn clear_search(&mut self, window: &mut Window, cx: &mut gpui_kit::App) {
        self.search_query.clear();
        if let Some(input) = &self.search_input {
            input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
    }

    /// Discard the previous document's search state when switching documents.
    ///
    /// The clear paths used to set `search_query` directly, which is only a
    /// *mirror* of `search_input`. The visible text box therefore kept the
    /// previous document's query while the panel's own status line read "Enter
    /// search query above" (because the mirror was empty) — and pressing
    /// Search then ran an empty query and appeared to do nothing. Re-reading
    /// the editor here keeps the two in lockstep without needing the `Window`
    /// that `clear_search` requires.
    pub fn reset_search(&mut self, cx: &mut gpui_kit::App) {
        self.search_results.clear();
        self.is_searching = false;
        self.on_search_input_changed(cx);
    }

    /// Half-open range of page indices whose thumbnail cards should be built,
    /// derived from the strip's live scroll position.
    ///
    /// The viewport height comes from the scroll handle: GPUI sets `max_offset`
    /// to `content_size - bounds` on each prepaint, so
    /// `content_size - max_offset` is the current viewport height. The width is
    /// *always* capped at [`MAX_THUMB_WINDOW`]: before the first layout pass
    /// `max_offset` is zero, which would make the derived viewport equal the
    /// whole document and reintroduce the O(total_pages) build.
    pub fn thumbnail_window(&self, total_pages: usize) -> (usize, usize) {
        if total_pages == 0 {
            return (0, 0);
        }
        let content_h = px(thumbnail_content_height(total_pages));
        let viewport_h = (content_h - self.thumb_scroll.max_offset().y).max(px(0.0));
        let scrolled = (-self.thumb_scroll.offset().y).max(px(0.0));

        // Invert `thumbnail_top_in_content`: page `k` starts at
        // `THUMB_PADDING + STRIDE * k`, so the page covering `scrolled` is
        // `floor((scrolled - THUMB_PADDING) / STRIDE)`.
        let overscanned = (scrolled - px(THUMB_OVERSCAN)).max(px(0.0));
        let first = (((overscanned - px(THUMB_PADDING)) / px(THUMB_STRIDE))
            .floor()
            .max(0.0) as usize)
            .min(total_pages - 1);

        // Cover everything down to the bottom of the viewport plus overscan,
        // then one extra card so a partially-visible card at the edge is always
        // built rather than flickering in as it scrolls into view.
        let needed_to = scrolled + viewport_h + px(THUMB_OVERSCAN);
        let last = (((needed_to - px(THUMB_PADDING)) / px(THUMB_STRIDE))
            .floor()
            .max(0.0) as usize)
            .saturating_add(2)
            .min(total_pages);
        let last = last.max(first + 1);

        if last - first <= MAX_THUMB_WINDOW {
            (first, last)
        } else {
            // Too wide: keep the window around the scroll position instead.
            let start = first.min(total_pages.saturating_sub(MAX_THUMB_WINDOW));
            (start, start + MAX_THUMB_WINDOW)
        }
    }

    /// True when `path` is something this app should try to open.
    ///
    /// Kept in one place so every entry point (drop handler, command line,
    /// recent files) applies the same rule. A directory or a non-PDF produced
    /// a permanent unrenderable tab before this was centralised.
    pub fn is_openable_pdf(path: &std::path::Path) -> bool {
        (path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
            || crate::comic::is_comic_or_image(path))
            && path.is_file()
    }

    /// Bring `page_idx`'s thumbnail into view in the strip.
    ///
    /// Clamped against the strip's own content height rather than the scroll
    /// handle's `max_offset`: before the first layout pass `max_offset` is zero,
    /// which would pin the strip at the top and make "jump to page N" a no-op.
    /// GPUI re-clamps against the real bounds on the next prepaint regardless.
    pub fn scroll_thumbnails_to(&mut self, page_idx: usize, total_pages: usize) {
        // Use the same `thumbnail_top_in_content` the layout uses, so "jump to
        // page N" lands on N's card rather than N cards' worth of scroll off.
        let target = px(-thumbnail_top_in_content(page_idx));
        let min = px(-thumbnail_content_height(total_pages));
        self.thumb_scroll
            .set_offset(Point::new(px(0.0), target.clamp(min, px(0.0))));
    }

    pub fn render<V: 'static + gpui_kit::Render>(
        &self,
        cx: &mut Context<V>,
        total_pages: usize,
        current_page: usize,
        annotations: &[crate::models::Annotation],
        on_action: impl Fn(&mut V, SidebarAction, &mut Window, &mut Context<V>) + 'static + Copy,
    ) -> AnyElement {
        let primary = cx.theme().primary;
        let border = cx.theme().border;
        let accent = cx.theme().accent;
        let background = cx.theme().background;
        let muted = cx.theme().muted;
        let muted_fg = cx.theme().muted_foreground;
        let fg = cx.theme().foreground;

        if !self.is_open {
            return div()
                .flex()
                .flex_col()
                .items_center()
                .w_10()
                .border_r_1()
                .border_color(border)
                .bg(muted)
                .py_2()
                .child(
                    // Icon-only, so it needs a tooltip. The bare "▶" glyph had
                    // neither a name nor an explanation.
                    Button::new("btn-expand-sidebar")
                        .icon(IconName::PanelLeft)
                        .ghost()
                        .tooltip("Show sidebar")
                        .on_click(cx.listener(move |v, _, w, cx| {
                            on_action(v, SidebarAction::ToggleOpen, w, cx)
                        })),
                )
                .into_any_element();
        }

        let modes = [
            (
                SidebarMode::Thumbnails,
                IconName::GalleryVerticalEnd,
                "Pages",
            ),
            (SidebarMode::Bookmarks, IconName::BookOpen, "Bookmarks"),
            (
                SidebarMode::Annotations,
                IconName::FileText,
                "Notes & Annotations",
            ),
            (SidebarMode::Search, IconName::Search, "Search in Document"),
            (SidebarMode::Attachments, IconName::Folder, "Attachments"),
            (SidebarMode::Layers, IconName::Frame, "Layers"),
            (SidebarMode::Links, IconName::ExternalLink, "Links"),
        ];

        let cur_mode = self.mode;

        let content: AnyElement = match cur_mode {
            SidebarMode::Thumbnails => {
                // Virtualized on the *scroll position*, not the selected page,
                // so the panel still navigates the whole document. Building one
                // card per page meant a 1000-page document created 1000 element
                // subtrees every frame, on top of the canvas's own cards.
                let (first, last) = self.thumbnail_window(total_pages);
                // Derived from the same helpers the scroll maths uses, so the
                // spacers and the window can never disagree about where a page
                // sits.
                //
                // Each card supplies its own trailing gap (below), so
                // `thumbnail_content_height` counts only `n - 1` gaps and the
                // last built card contributes `THUMB_CARD_H`, not a whole stride.
                // The bottom spacer therefore sheds the one strided gap the
                // final card does not need.
                let top_pad = thumbnail_top_in_content(first);
                let bottom_pad = THUMB_PADDING
                    + THUMB_STRIDE * total_pages.saturating_sub(last) as f32
                    - THUMB_GAP;

                let mut thumb_cards: Vec<AnyElement> = Vec::new();
                if top_pad > 0.0 {
                    thumb_cards.push(div().flex_none().h(px(top_pad)).into_any_element());
                }
                for page_idx in first..last {
                    let is_selected = page_idx == current_page;
                    let click_listener = cx.listener(move |v, _, w, cx| {
                        on_action(v, SidebarAction::SelectPage(page_idx), w, cx)
                    });

                    // Maintain true page aspect ratio (e.g. portrait A4 ~1:1.414)
                    // centered within the fixed-stride thumbnail card slot.
                    let max_w = (self.width - 44.0).max(100.0);
                    let max_h = (THUMB_CARD_H - 16.0).max(50.0);
                    let (disp_w, disp_h) = if let Some(thumb_img) = self.thumbnails.get(&page_idx) {
                        let size = thumb_img.size(0);
                        let (w, h) = (size.width.0 as f32, size.height.0 as f32);
                        if w > 0.0 && h > 0.0 {
                            let scale = (max_w / w).min(max_h / h);
                            (px((w * scale).round()), px((h * scale).round()))
                        } else {
                            (px(124.0), px(176.0))
                        }
                    } else {
                        // Standard portrait A4 proportions (124px × 176px) for loading placeholders
                        (px(124.0), px(176.0))
                    };

                    thumb_cards.push(
                        div()
                            .id(SharedString::from(format!("side-page-{}", page_idx)))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .relative()
                            // Explicit height: this is what makes the laid-out
                            // pitch equal THUMB_STRIDE. Nothing in the card may
                            // be sized by its content, or the strip grows past
                            // what the scroll maths expects.
                            //
                            // The inter-card gap is this card's own bottom margin
                            // rather than a `.gap()` on the scroll container. The
                            // spacers already count `THUMB_STRIDE` (card + gap),
                            // so a container gap applied a second one: every card
                            // sat `THUMB_GAP` below `thumbnail_top_in_content` and
                            // the strip emitted `2 * THUMB_GAP` more than
                            // `thumbnail_content_height` reports, which left the
                            // last 16px of the strip unreachable.
                            .h(px(THUMB_CARD_H))
                            .mb(px(THUMB_GAP))
                            .p_2()
                            .rounded_md()
                            .border_1()
                            .border_color(if is_selected { primary } else { border })
                            .bg(if is_selected { accent } else { background })
                            .on_click(click_listener)
                            .child(if let Some(thumb_img) = self.thumbnails.get(&page_idx) {
                                div()
                                    .w(disp_w)
                                    .h(disp_h)
                                    .bg(gpui_kit::white())
                                    .overflow_hidden()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(border)
                                    .shadow_sm()
                                    .child(img(thumb_img.clone()).size_full())
                            } else {
                                div()
                                    .w(disp_w)
                                    .h(disp_h)
                                    .bg(muted)
                                    .overflow_hidden()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(border)
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(format!("Page {}", page_idx + 1))
                            })
                            .child(
                                div().absolute().top_1().right_1().child(
                                    Button::new(SharedString::from(format!(
                                        "thumb-quicklook-{page_idx}"
                                    )))
                                    .icon(gpui_kit::assets::IconName::Expand)
                                    .ghost()
                                    .xsmall()
                                    .tooltip("Quick Look page")
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        cx.stop_propagation();
                                        on_action(v, SidebarAction::QuickLookPage(page_idx), w, cx);
                                    })),
                                ),
                            )
                            .child(
                                // Absolutely positioned, so the page number
                                // cannot contribute to the card's height. It
                                // used to be a sibling in the flex column, which
                                // made the card ~6px taller than THUMB_STRIDE and
                                // is what made the scroll maths drift.
                                div()
                                    .absolute()
                                    .bottom_1()
                                    .right_1()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(background.opacity(0.85))
                                    .text_color(fg)
                                    .text_xs()
                                    .child(format!("{}", page_idx + 1)),
                            )
                            .into_any_element(),
                    );
                }
                if bottom_pad > 0.0 {
                    thumb_cards.push(div().flex_none().h(px(bottom_pad)).into_any_element());
                }

                // Outer relative container hosts both the scrollable thumbnail strip
                // and the vertical scrollbar overlay anchored to its viewport.
                div()
                    .id("sidebar-thumbnails-container")
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .child(
                        // `overflow_y_scroll` + `track_scroll`: GPUI owns the wheel
                        // handling and clamping, and notifies on every change so this
                        // window is recomputed.
                        div()
                            .id("sidebar-thumbnails-scroll")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .size_full()
                            // Horizontal padding: left inset for card margin and
                            // right inset for scrollbar clearance.
                            .pl_2()
                            .pr_3()
                            .overflow_y_scroll()
                            .track_scroll(&self.thumb_scroll)
                            .children(thumb_cards),
                    )
                    .child(Scrollbar::vertical(&self.thumb_scroll).mode(ScrollbarMode::Always))
                    .into_any_element()
            }

            SidebarMode::Bookmarks => {
                if self.bookmarks.is_empty() {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .text_xs()
                        .text_color(muted_fg)
                        .child("No bookmarks in this document.")
                        .into_any_element()
                } else if let Some(tree_state) = self.bookmark_tree.as_ref() {
                    let owner = cx.entity().clone();
                    div()
                        .flex_1()
                        .size_full()
                        .p_2()
                        .child(tree(tree_state, move |ix, entry, selected, _window, cx| {
                            let id_str = entry.item().id.as_ref();
                            let target_page = id_str
                                .strip_prefix("bm:page:")
                                .and_then(|rest| rest.split(':').next())
                                .and_then(|p| p.parse::<usize>().ok());
                            let target_uri = id_str
                                .strip_prefix("bm:uri:")
                                .and_then(|rest| rest.split_once(':').map(|(_, u)| u.to_string()));
                            let indent = px(12.0 * entry.depth() as f32 + 6.0);
                            let title = entry.item().label.clone();
                            let is_folder = entry.is_folder();
                            let is_expanded = entry.is_expanded();
                            let owner = owner.clone();
                            let muted = cx.theme().muted;
                            let muted_fg = cx.theme().muted_foreground;
                            let fg = cx.theme().foreground;
                            let badge = if let Some(p) = target_page {
                                Some(format!("p. {}", p + 1))
                            } else if target_uri.is_some() {
                                Some("URL".to_string())
                            } else {
                                None
                            };
                            ListItem::new(ix)
                                .selected(selected)
                                .pl(indent)
                                .on_click(move |_, window, cx| {
                                    if let Some(p) = target_page {
                                        owner.update(cx, |v, cx| {
                                            on_action(
                                                v,
                                                SidebarAction::SelectBookmark(p),
                                                window,
                                                cx,
                                            )
                                        });
                                    } else if let Some(ref uri) = target_uri {
                                        cx.open_url(uri);
                                    }
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .w_full()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap_1()
                                                .flex_1()
                                                .overflow_hidden()
                                                .when(is_folder, |el| {
                                                    el.child(
                                                        Icon::new(if is_expanded {
                                                            IconName::ChevronDown
                                                        } else {
                                                            IconName::ChevronRight
                                                        })
                                                        .xsmall(),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(fg)
                                                        .overflow_hidden()
                                                        .child(title),
                                                ),
                                        )
                                        .when_some(badge, |el, label| {
                                            el.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .bg(muted)
                                                    .rounded_sm()
                                                    .text_xs()
                                                    .text_color(muted_fg)
                                                    .child(label),
                                            )
                                        }),
                                )
                        }))
                        .into_any_element()
                } else {
                    let mut items = Vec::new();
                    for (idx, bm) in self.bookmarks.iter().enumerate() {
                        let target_page = bm.page_index;
                        let uri = bm.uri.clone();
                        let title = bm.title.clone();
                        let badge = match target_page {
                            Some(p) => format!("p. {}", p + 1),
                            None if uri.is_some() => "URL".to_string(),
                            None => String::new(),
                        };
                        let id_suffix = target_page.map_or_else(
                            || {
                                if uri.is_some() {
                                    "uri".to_string()
                                } else {
                                    "hdr".to_string()
                                }
                            },
                            |p| p.to_string(),
                        );
                        items.push(
                            div()
                                .id(SharedString::from(format!(
                                    "bm-item-{idx}-{id_suffix}-{title}"
                                )))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .hover(|s| s.bg(accent))
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    if let Some(p) = target_page {
                                        on_action(v, SidebarAction::SelectBookmark(p), w, cx);
                                    } else if let Some(ref u) = uri {
                                        cx.open_url(u);
                                    }
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(fg)
                                        .overflow_hidden()
                                        .child(title),
                                )
                                .when(!badge.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .bg(muted)
                                            .rounded_sm()
                                            .text_xs()
                                            .text_color(muted_fg)
                                            .child(badge),
                                    )
                                }),
                        );
                    }
                    div()
                        .id("sidebar-bookmarks-scroll")
                        .flex()
                        .flex_col()
                        .size_full()
                        .gap_1()
                        .p_2()
                        .overflow_y_scrollbar()
                        .children(items)
                        .into_any_element()
                }
            }

            SidebarMode::Annotations => {
                if annotations.is_empty() {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .text_xs()
                        .text_color(muted_fg)
                        .child("No annotations in this document.")
                        .into_any_element()
                } else {
                    let mut items = Vec::new();
                    for ann in annotations {
                        let ann_id = ann.id;
                        let page_idx = ann.page;
                        let type_str = match &ann.style {
                            crate::models::AnnotationStyle::Highlight { .. } => "Highlight",
                            crate::models::AnnotationStyle::Rectangle { .. } => "Rectangle",
                            crate::models::AnnotationStyle::Circle { .. } => "Circle",
                            crate::models::AnnotationStyle::Line { .. } => "Line",
                            crate::models::AnnotationStyle::Arrow { .. } => "Arrow",
                            crate::models::AnnotationStyle::Ink { .. } => "Ink",
                            crate::models::AnnotationStyle::StickyNote { comment, .. } => {
                                if comment.is_empty() {
                                    "Note"
                                } else {
                                    comment.as_str()
                                }
                            }
                            crate::models::AnnotationStyle::Text { text, .. } => text.as_str(),
                            crate::models::AnnotationStyle::Redact { .. } => "Redact",
                            crate::models::AnnotationStyle::Underline { .. } => "Underline",
                            crate::models::AnnotationStyle::Strikeout { .. } => "Strikeout",
                        };

                        items.push(
                            div()
                                .id(SharedString::from(format!("ann-card-{}", ann_id)))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(border)
                                .bg(background)
                                .hover(|s| s.bg(accent))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ann-info-{}", ann_id)))
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            on_action(v, SidebarAction::SelectPage(page_idx), w, cx)
                                        }))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(fg)
                                                .child(type_str.to_string()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted_fg)
                                                .child(format!("Page {}", page_idx + 1)),
                                        ),
                                )
                                .child(
                                    Button::new(format!("btn-del-ann-{}", ann_id))
                                        .icon(IconName::Delete)
                                        .ghost()
                                        .small()
                                        .tooltip("Delete this annotation")
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            on_action(
                                                v,
                                                SidebarAction::DeleteAnnotation(ann_id),
                                                w,
                                                cx,
                                            )
                                        })),
                                ),
                        );
                    }
                    div()
                        .id("sidebar-annotations-scroll")
                        .flex()
                        .flex_col()
                        .size_full()
                        .gap_1p5()
                        .p_2()
                        .overflow_y_scrollbar()
                        .children(items)
                        .into_any_element()
                }
            }

            SidebarMode::Search => {
                let match_count = self.search_results.len();
                let is_searching = self.is_searching;

                let search_box = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .border_b_1()
                    .border_color(border)
                    .bg(muted)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(fg).child("Find in Document"))
                            .child(
                                Button::new("btn-clear-search")
                                    .label("Clear")
                                    .ghost()
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        on_action(v, SidebarAction::ClearSearch, w, cx)
                                    })),
                            ),
                    )
                    // The actual query field. Its absence was why
                    // `SidebarAction::SearchQuery` was never constructed and
                    // in-document search could not be started at all.
                    .when_some(self.search_input.as_ref(), |el, input| {
                        el.child(
                            Input::new(input)
                                .id("sidebar-search-input")
                                .small()
                                .w_full(),
                        )
                    })
                    .child(
                        // A disabled button is the honest state here: the
                        // handler's `if !is_searching` guard made a pending
                        // search look clickable while doing nothing.
                        Button::new("btn-exec-search")
                            .icon(if is_searching {
                                Icon::new(IconName::Loader).small()
                            } else {
                                Icon::new(IconName::Search)
                            })
                            .label(if is_searching {
                                "Searching…"
                            } else {
                                "Search"
                            })
                            .primary()
                            .small()
                            .disabled(is_searching)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                on_action(v, SidebarAction::ExecuteSearch, w, cx)
                            })),
                    )
                    .child(div().text_xs().text_color(muted_fg).child(if is_searching {
                        "Searching the whole document…".to_string()
                    } else if match_count > 0 {
                        format!("Found {match_count} occurrences")
                    } else if !self.search_query.is_empty() {
                        "No matches found".to_string()
                    } else {
                        "Type a query, then press Search.".to_string()
                    }));

                let search_results: std::rc::Rc<Vec<crate::models::SearchResultItem>> =
                    std::rc::Rc::new(self.search_results.clone());
                let item_sizes = std::rc::Rc::new(vec![
                    gpui_kit::size(px(260.0), px(58.0));
                    search_results.len()
                ]);
                let results_for_list = search_results.clone();
                let search_vlist = v_virtual_list(
                    cx.entity().clone(),
                    "sidebar-search-vlist",
                    item_sizes,
                    move |_view, range, _window, cx| {
                        range
                            .map(|idx| {
                                let item = &results_for_list[idx];
                                let page = item.page_index;
                                let snippet = item.text.clone();
                                let (x, y, w, h) = (item.x, item.y, item.width, item.height);
                                let res_id = format!("search-res-{page}-{:.1}-{:.1}", x, y);
                                div()
                                    .id(SharedString::from(res_id))
                                    .h(px(54.0))
                                    .mb(px(4.0))
                                    .flex()
                                    .flex_col()
                                    .p_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(border)
                                    .bg(background)
                                    .hover(|s| s.bg(accent))
                                    .on_click(cx.listener(move |v, _, win, cx| {
                                        on_action(
                                            v,
                                            SidebarAction::SelectSearchResult(page, x, y, w, h),
                                            win,
                                            cx,
                                        )
                                    }))
                                    .child(
                                        div().flex().flex_row().justify_between().child(
                                            div()
                                                .text_xs()
                                                .text_color(primary)
                                                .child(format!("Page {}", page + 1)),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(fg)
                                            .overflow_hidden()
                                            .truncate()
                                            .child(snippet),
                                    )
                                    .into_any_element()
                            })
                            .collect()
                    },
                );

                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .child(search_box)
                    .child(
                        div()
                            .id("sidebar-search-results-scroll")
                            .flex_1()
                            .min_h_0()
                            .p_2()
                            .child(search_vlist),
                    )
                    .into_any_element()
            }

            SidebarMode::Attachments => {
                if self.attachments.is_empty() {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .text_xs()
                        .text_color(muted_fg)
                        .child("No embedded attachments found.")
                        .into_any_element()
                } else {
                    let mut items = Vec::new();
                    for att in self.attachments.iter() {
                        let name = att.name.clone();
                        let size = att.size;
                        // Stable key: `object_id` when the PDF provided one,
                        // otherwise the embedded file's name.
                        let key = match att.object_id {
                            Some((num, generation)) => format!("{num}-{generation}"),
                            None => name.clone(),
                        };
                        items.push(
                            div()
                                .id(SharedString::from(format!("att-{key}")))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(border)
                                .bg(background)
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .child(div().text_xs().text_color(fg).child(name))
                                        .child(
                                            div().text_xs().text_color(muted_fg).child(
                                                human_bytes(size.unwrap_or(0).max(0) as u64),
                                            ),
                                        ),
                                ),
                        );
                    }
                    div()
                        .id("sidebar-attachments-scroll")
                        .flex()
                        .flex_col()
                        .size_full()
                        .gap_1p5()
                        .p_2()
                        .overflow_y_scrollbar()
                        .children(items)
                        .into_any_element()
                }
            }

            SidebarMode::Layers => {
                if self.layers.is_empty() {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .text_xs()
                        .text_color(muted_fg)
                        .child("No optional content layers.")
                        .into_any_element()
                } else {
                    let mut items = Vec::new();
                    for (idx, layer) in self.layers.iter().enumerate() {
                        let name = layer.name.clone();
                        let is_vis = layer.visible;
                        let (num, generation) = layer.object_id;
                        items.push(
                            div()
                                .id(SharedString::from(format!("layer-{num}-{generation}")))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .p_2()
                                .rounded_md()
                                .border_1()
                                .border_color(border)
                                .bg(background)
                                .child(div().text_xs().text_color(fg).child(name))
                                .child(
                                    Button::new(format!("btn-layer-{num}-{generation}"))
                                        .label(if is_vis { "Visible" } else { "Hidden" })
                                        .ghost()
                                        .small()
                                        .tooltip(if is_vis {
                                            "Hide this layer"
                                        } else {
                                            "Show this layer"
                                        })
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            on_action(
                                                v,
                                                SidebarAction::ToggleLayer(idx, !is_vis),
                                                w,
                                                cx,
                                            )
                                        })),
                                ),
                        );
                    }
                    div()
                        .id("sidebar-layers-scroll")
                        .flex()
                        .flex_col()
                        .size_full()
                        .gap_1p5()
                        .p_2()
                        .overflow_y_scrollbar()
                        .children(items)
                        .into_any_element()
                }
            }

            SidebarMode::Links => {
                if self.links.is_empty() {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .text_center()
                                .child("No link annotations in this document."),
                        )
                        .child(div().text_xs().text_color(muted_fg).text_center().child(
                            "Internal jumps and external URLs found on any page are listed here.",
                        ))
                        .into_any_element()
                } else {
                    let mut items = Vec::new();
                    for (idx, link) in self.links.iter().enumerate() {
                        let info = link.clone();
                        let key = match (link.target_page, link.url.as_deref()) {
                            (Some(target), _) => {
                                format!("link-{idx}-{}-page-{}", link.page, target)
                            }
                            (None, Some(url)) => format!("link-{idx}-{}-url-{}", link.page, url),
                            (None, None) => format!("link-{idx}-{}-none", link.page),
                        };
                        let is_external = link.kind == crate::models::LinkKind::External;
                        let (badge, badge_fg) = if is_external {
                            ("URL", muted_fg)
                        } else {
                            ("Page", fg)
                        };
                        items.push(
                            div()
                                .id(SharedString::from(key))
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .hover(|s| s.bg(accent))
                                // Internal links are followed in-place; a URL
                                // is delegated to the OS browser by the owner's
                                // handler.
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    on_action(v, SidebarAction::FollowLink(info.clone()), w, cx)
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(fg)
                                        .overflow_hidden()
                                        .child(link.target_label()),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .bg(muted)
                                        .rounded_sm()
                                        .text_xs()
                                        .text_color(badge_fg)
                                        .child(format!("{} {}", badge, link.page + 1)),
                                ),
                        );
                    }
                    div()
                        .id("sidebar-links-scroll")
                        .flex()
                        .flex_col()
                        .size_full()
                        .gap_1p5()
                        .p_2()
                        .overflow_y_scrollbar()
                        .children(items)
                        .into_any_element()
                }
            }
        };

        div()
            .flex()
            .flex_col()
            .w(px(self.width))
            .border_r_1()
            .border_color(border)
            .bg(background)
            .child({
                let mut mode_buttons = Vec::new();
                for (m, icon, label) in modes {
                    let is_active = m == cur_mode;
                    let click_listener = cx.listener(move |v, _, w, cx| {
                        on_action(v, SidebarAction::SelectMode(m), w, cx)
                    });
                    mode_buttons.push(
                        Button::new(format!("side-mode-{:?}", m))
                            .icon(icon)
                            .ghost()
                            .small()
                            // The active panel is a *selection*, not the
                            // primary commit of a decision area.
                            .selected(is_active)
                            .tooltip(label)
                            .on_click(click_listener),
                    );
                }
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_1p5()
                    .border_b_1()
                    .border_color(border)
                    .bg(muted)
                    .children(mode_buttons)
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(content),
            )
            .into_any_element()
    }
}
