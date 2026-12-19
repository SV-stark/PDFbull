use gpui_kit::component::ActiveTheme;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::v_virtual_list;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogAction {
    ToggleOpen,
    Clear,
    CopyAll,
    SetFilter(&'static str),
}

/// Maximum number of log lines kept in the developer console.
const MAX_LOG_ENTRIES: usize = 1000;

#[derive(Clone)]
pub struct LogConsoleState {
    pub is_open: bool,
    pub height: f32,
    pub filter_level: Option<&'static str>,
    /// `VecDeque` + a monotonically increasing sequence number: the old
    /// `Vec::remove(0)` memmoved every surviving `String` on each log line once
    /// the buffer was full, and index-derived element ids shifted on every
    /// append (and re-indexed entirely on every filter change), churning up to
    /// 1000 keyed element states per frame.
    pub entries: std::collections::VecDeque<(u64, String, &'static str)>,
    next_seq: u64,
}

impl Default for LogConsoleState {
    fn default() -> Self {
        Self::new()
    }
}

impl LogConsoleState {
    pub fn new() -> Self {
        let mut state = Self {
            is_open: false,
            height: 180.0,
            filter_level: None,
            entries: std::collections::VecDeque::new(),
            next_seq: 0,
        };
        state.log(
            concat!(
                "[INFO] PDFbull GPUI Engine v",
                env!("CARGO_PKG_VERSION"),
                " initialized."
            ),
            "info",
        );
        state.log("[INFO] GPU acceleration active: zpdf-render-cpu (tiny-skia) → DirectX 11 texture pipeline. Memory-bounded render cache enabled.", "info");
        state
    }

    pub fn log(&mut self, msg: impl Into<String>, level: &'static str) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.push_back((seq, msg.into(), level));
        while self.entries.len() > MAX_LOG_ENTRIES {
            self.entries.pop_front();
        }
    }

    /// Pull any buffered tracing entries from `crate::logging::recent_logs()`.
    pub fn sync_from_logging(&mut self) {
        let logs = crate::logging::recent_logs();
        self.entries.clear();
        for entry in logs {
            let lvl = match entry.level.as_str() {
                "ERROR" => "error",
                "WARN" => "warn",
                "DEBUG" | "TRACE" => "debug",
                _ => "info",
            };
            let formatted = format!("[{}] [{}] {}", entry.time, entry.level, entry.message);
            self.log(formatted, lvl);
        }
    }

    /// Plain-text dump of the buffer, for the clipboard.
    pub fn as_text(&self) -> String {
        self.entries
            .iter()
            .map(|(_, msg, _)| msg.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn render<V: Render + 'static>(
        &self,
        window: &Window,
        cx: &mut Context<V>,
        on_action: impl Fn(&mut V, LogAction, &mut Window, &mut Context<V>) + 'static + Copy,
    ) -> Option<AnyElement> {
        if !self.is_open {
            return None;
        }

        let border = cx.theme().border;
        let bg = cx.theme().background;
        let muted = cx.theme().muted;
        let fg = cx.theme().foreground;
        let muted_fg = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let warning = cx.theme().warning;
        let cur_filter = self.filter_level.unwrap_or("all");

        let filtered_entries: std::rc::Rc<Vec<(u64, String, &'static str)>> = std::rc::Rc::new(
            self.entries
                .iter()
                .filter(|(_, _, lvl)| cur_filter == "all" || lvl == &cur_filter)
                .cloned()
                .collect(),
        );
        let row_h = window.rem_size() * 1.25;
        let item_sizes = std::rc::Rc::new(vec![
            gpui_kit::size(px(1600.0), row_h);
            filtered_entries.len()
        ]);
        let entries_for_list = filtered_entries.clone();
        let vlist = v_virtual_list(
            cx.entity().clone(),
            "log-vlist",
            item_sizes,
            move |_view, range, _window, _cx| {
                range
                    .map(|idx| {
                        let (seq, ref msg, lvl) = entries_for_list[idx];
                        let (prefix, color) = match lvl {
                            "error" => ("[ERROR]", danger),
                            "warn" => ("[WARN]", warning),
                            _ => ("[INFO]", muted_fg),
                        };
                        div()
                            .id(SharedString::from(format!("log-entry-{}", seq)))
                            .h(row_h)
                            .text_xs()
                            .text_color(color)
                            .whitespace_nowrap()
                            .child(format!("{} {}", prefix, msg))
                            .into_any_element()
                    })
                    .collect()
            },
        );

        Some(
            div()
                .flex()
                .flex_col()
                .h(px(self.height))
                .border_t_1()
                .border_color(border)
                .bg(bg)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .h_8()
                        .px_3()
                        .bg(muted)
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(fg)
                                        .child("Developer Log Console"),
                                )
                                .child(
                                    Button::new("log-filter-all")
                                        .label("All")
                                        .ghost()
                                        .when(cur_filter == "all", |b| b.primary())
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            on_action(v, LogAction::SetFilter("all"), w, cx)
                                        })),
                                )
                                .child(
                                    Button::new("log-filter-info")
                                        .label("Info")
                                        .ghost()
                                        .when(cur_filter == "info", |b| b.primary())
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            on_action(v, LogAction::SetFilter("info"), w, cx)
                                        })),
                                )
                                .child(
                                    Button::new("log-filter-warn")
                                        .label("Warn")
                                        .ghost()
                                        .when(cur_filter == "warn", |b| b.primary())
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            on_action(v, LogAction::SetFilter("warn"), w, cx)
                                        })),
                                )
                                .child(
                                    Button::new("log-filter-error")
                                        .label("Error")
                                        .ghost()
                                        .when(cur_filter == "error", |b| b.primary())
                                        .on_click(cx.listener(move |v, _, w, cx| {
                                            on_action(v, LogAction::SetFilter("error"), w, cx)
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_1()
                                .child(Button::new("log-copy").label("Copy All").ghost().on_click(
                                    cx.listener(move |v, _, w, cx| {
                                        on_action(v, LogAction::CopyAll, w, cx)
                                    }),
                                ))
                                .child(Button::new("log-clear").label("Clear").ghost().on_click(
                                    cx.listener(move |v, _, w, cx| {
                                        on_action(v, LogAction::Clear, w, cx)
                                    }),
                                ))
                                .child(Button::new("log-close").label("×").ghost().on_click(
                                    cx.listener(move |v, _, w, cx| {
                                        on_action(v, LogAction::ToggleOpen, w, cx)
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .id("log-console-scroll")
                        .flex_1()
                        .min_h_0()
                        .size_full()
                        .p_3()
                        .child(vlist),
                )
                .into_any_element(),
        )
    }
}
