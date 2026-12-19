use super::PdfbullView;
use crate::ui_gpui::log_console::{LogAction, LogConsoleState};
use gpui_kit::*;

/// Child `Entity` view for the Log Console drawer so `gpui-fast` caches its
/// subtree independently of the main document canvas and avoids cloning
/// `LogConsoleState` on every frame.
pub struct LogConsoleView {
    pub state: LogConsoleState,
    parent: gpui_kit::WeakEntity<PdfbullView>,
}

impl LogConsoleView {
    pub(super) fn new(state: LogConsoleState, parent: gpui_kit::WeakEntity<PdfbullView>) -> Self {
        Self { state, parent }
    }
}

impl Render for LogConsoleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.state
            .render(window, cx, |view, action, _, cx| match action {
                LogAction::ToggleOpen => {
                    view.state.is_open = !view.state.is_open;
                    if view.state.is_open {
                        view.state.sync_from_logging();
                    }
                    cx.notify();
                    let _ = view.parent.update(cx, |_, cx| cx.notify());
                }
                LogAction::Clear => {
                    crate::logging::clear_logs();
                    view.state.entries.clear();
                    cx.notify();
                }
                LogAction::CopyAll => {
                    let text = view.state.as_text();
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    let _ = view.parent.update(cx, |this, cx| {
                        this.status_message = Some("Logs copied to clipboard.".into());
                        cx.notify();
                    });
                }
                LogAction::SetFilter(lvl) => {
                    view.state.filter_level = if lvl == "all" { None } else { Some(lvl) };
                    cx.notify();
                }
            })
            .unwrap_or_else(|| div().into_any_element())
    }
}

/// Child `Entity` view for the Ribbon action strip (`gpui-fast` retained subtree).
pub struct RibbonStripView {
    pub(super) parent: gpui_kit::WeakEntity<PdfbullView>,
}

impl Render for RibbonStripView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(parent) = self.parent.upgrade() else {
            return div().into_any_element();
        };
        let ribbon = parent.read(cx).ribbon.clone();
        ribbon.render_strip(cx, |view, action, window, cx| {
            let _ = view.parent.update(cx, |this, cx| {
                this.handle_ribbon_action(action, window, cx);
                cx.notify();
            });
        })
    }
}

/// Child `Entity` view for the left Sidebar (`gpui-fast` retained subtree).
pub struct SidebarView {
    pub(super) parent: gpui_kit::WeakEntity<PdfbullView>,
}

impl Render for SidebarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(parent) = self.parent.upgrade() else {
            return div().into_any_element();
        };
        let (sidebar, total, current, annotations) = {
            let p = parent.read(cx);
            (
                p.sidebar.clone(),
                p.viewport.total_pages,
                p.viewport.current_page,
                p.viewport.annotations.clone(),
            )
        };
        sidebar.render(
            cx,
            total,
            current,
            &annotations,
            |view, action, window, cx| {
                let _ = view.parent.update(cx, |this, cx| {
                    this.handle_sidebar_action(action, window, cx)
                });
            },
        )
    }
}

/// Child `Entity` view for the document Canvas (`gpui-fast` retained subtree).
pub struct CanvasView {
    pub(super) parent: gpui_kit::WeakEntity<PdfbullView>,
}

impl Render for CanvasView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(parent) = self.parent.upgrade() else {
            return div().into_any_element();
        };
        let viewport = parent.read(cx).viewport.clone();
        viewport.render(
            cx,
            |view, page_idx, pos, click_count, window, cx| {
                let _ = view.parent.update(cx, |this, cx| {
                    this.start_drag_selection(page_idx, pos, click_count, window, cx);
                });
            },
            |view, _page_idx, pos, pressed_button, window, cx| {
                let _ = view.parent.update(cx, |this, cx| {
                    this.update_drag_selection(pos, pressed_button, window, cx);
                });
            },
            |view, _page_idx, pos, window, cx| {
                let _ = view.parent.update(cx, |this, cx| {
                    PdfbullView::finish_drag_selection(this, pos, window, cx);
                });
            },
            |view, event, _, cx| {
                let _ = view.parent.update(cx, |this, cx| {
                    this.handle_canvas_scroll_wheel(event, cx);
                });
            },
        )
    }
}
