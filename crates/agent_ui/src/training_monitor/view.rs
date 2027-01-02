use std::ops::Range;

use gpui::{
    Action, App, Context, EventEmitter, FocusHandle, Focusable, Render, Window, prelude::*,
    uniform_list,
};
use ui::{ButtonStyle, TintColor, Tooltip, WithScrollbar, prelude::*};
use workspace::dock::{DockPosition, Panel, PanelEvent};

use super::{Source, Status, Toggle, TrainingMonitor};

impl EventEmitter<PanelEvent> for TrainingMonitor {}

impl Focusable for TrainingMonitor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Panel for TrainingMonitor {
    fn persistent_name() -> &'static str {
        "TrainingMonitor"
    }
    fn panel_key() -> &'static str {
        "TrainingMonitor"
    }
    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }
    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }
    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}
    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(280.)
    }
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::Server)
    }
    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("训练监控  Ctrl+Alt+Q")
    }
    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(Toggle)
    }
    fn activation_priority(&self) -> u32 {
        8
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        self.visible = active;
        if active {
            self.sync_scope(cx);
            if self.follow {
                self.scroll.scroll_to_bottom();
            }
            cx.notify();
        }
    }
}

fn metric(value: Option<f32>, suffix: &str) -> String {
    value.map_or_else(|| "–".to_owned(), |n| format!("{n:.0}{suffix}"))
}

fn memory(used: Option<u64>, total: Option<u64>) -> String {
    match (used, total) {
        (Some(used), Some(total)) => format!(
            "{:.1} / {:.1} GiB",
            used as f64 / 1024.,
            total as f64 / 1024.
        ),
        _ => "–".to_owned(),
    }
}

fn gauge(title: &str, value: String, percent: Option<f32>, cx: &App) -> impl IntoElement {
    let fill = percent.unwrap_or_default().clamp(0., 100.);
    let color = if fill >= 90. {
        cx.theme().status().warning
    } else {
        cx.theme().colors().text_accent
    };
    v_flex()
        .gap_0p5()
        .child(
            h_flex()
                .gap_1p5()
                .child(
                    Label::new(title.to_owned())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(Label::new(value).size(LabelSize::Small)),
        )
        .child(
            div()
                .h(px(2.))
                .w_full()
                .bg(cx.theme().colors().border)
                .child(div().h_full().w(gpui::relative(fill / 100.)).bg(color)),
        )
}

impl TrainingMonitor {
    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1()
            .flex_wrap()
            .px_2()
            .py_1()
            .child(
                Icon::new(IconName::Server)
                    .color(Color::Accent)
                    .size(IconSize::Small),
            )
            .child(Label::new("训练监控").weight(gpui::FontWeight::MEDIUM))
            .child(
                Button::new("open-experiments", "实验中心")
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text("实验中心  Ctrl+Alt+X"))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(super::OpenExperiments), cx)
                    }),
            )
            .when(self.archive_error.is_some(), |row| {
                row.child(
                    Label::new("记录失败")
                        .color(Color::Error)
                        .size(LabelSize::Small),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new(
                    "monitor-auto",
                    if self.auto_open {
                        "自动展开"
                    } else {
                        "手动展开"
                    },
                )
                .label_size(LabelSize::Small)
                .when(self.auto_open, |button| {
                    button.style(ButtonStyle::Tinted(TintColor::Accent))
                })
                .tooltip(Tooltip::text("新任务出现时自动展开，仅对当前窗口生效"))
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.auto_open = !panel.auto_open;
                    cx.notify();
                })),
            )
            .child(
                Button::new(
                    "monitor-follow",
                    if self.follow {
                        "暂停跟随"
                    } else {
                        "跟随最新"
                    },
                )
                .label_size(LabelSize::Small)
                .disabled(self.runs.is_empty())
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.follow = !panel.follow;
                    if panel.follow {
                        panel.manual_selection = false;
                        panel.selected = panel
                            .runs
                            .iter()
                            .rposition(|run| run.status.active())
                            .unwrap_or_else(|| panel.runs.len().saturating_sub(1));
                        panel.show_log(cx);
                        panel.scroll.scroll_to_bottom();
                    }
                    cx.notify();
                })),
            )
            .child(
                Button::new(
                    "monitor-copy",
                    if self.copied {
                        "已复制"
                    } else {
                        "复制日志"
                    },
                )
                .label_size(LabelSize::Small)
                .disabled(self.displayed.is_empty())
                .tooltip(Tooltip::text("复制当前日志片段  Ctrl+Alt+Shift+Q"))
                .on_click(cx.listener(|panel, _, _, cx| panel.copy(cx))),
            )
            .child(
                IconButton::new("monitor-close", IconName::Close)
                    .tooltip(Tooltip::text("收起监控，训练继续运行"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PanelEvent::Close))),
            )
    }

    fn resources(&self, cx: &App) -> impl IntoElement {
        let stats = &self.stats;
        let ram = stats.memory;
        let pid = self
            .runs
            .get(self.selected)
            .and_then(|run| match run.source {
                Source::Local { pid, .. } if run.status.active() => Some(pid),
                _ => None,
            });
        v_flex()
            .id("training-resources")
            .overflow_y_scroll()
            .max_h(rems(7.))
            .gap_1p5()
            .px_3()
            .py_1p5()
            .border_y_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_4()
                    .gap_y_1()
                    .child(gauge(
                        "CPU",
                        metric(stats.cpu_percent, "%"),
                        stats.cpu_percent,
                        cx,
                    ))
                    .child(gauge(
                        "内存",
                        memory(ram.map(|m| m.used_mib), ram.map(|m| m.total_mib)),
                        ram.map(|m| 100. * m.used_mib as f32 / m.total_mib as f32),
                        cx,
                    ))
                    .when_some(stats.gpu_warning, |row, warning| {
                        row.child(
                            Label::new(warning)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    }),
            )
            .children(stats.gpus.iter().map(|gpu| {
                let task = gpu
                    .processes
                    .iter()
                    .find(|process| Some(process.pid) == pid);
                h_flex()
                    .flex_wrap()
                    .gap_x_4()
                    .gap_y_1()
                    .child(
                        Label::new(format!("GPU {}  ·  {}", gpu.index, gpu.name))
                            .size(LabelSize::Small)
                            .color(Color::Accent),
                    )
                    .child(gauge(
                        "负载",
                        metric(gpu.utilization, "%"),
                        gpu.utilization,
                        cx,
                    ))
                    .child(gauge(
                        "显存",
                        memory(gpu.used_mib, gpu.total_mib),
                        gpu.used_mib
                            .zip(gpu.total_mib)
                            .map(|(used, total)| 100. * used as f32 / total as f32),
                        cx,
                    ))
                    .child(Label::new(metric(gpu.temperature, " °C")).size(LabelSize::Small))
                    .child(Label::new(metric(gpu.power_watts, " W")).size(LabelSize::Small))
                    .when_some(task.and_then(|process| process.used_mib), |row, used| {
                        row.child(
                            Label::new(format!("本进程 {used} MiB"))
                                .size(LabelSize::Small)
                                .color(Color::Success),
                        )
                    })
            }))
    }

    fn switch(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.runs.is_empty() {
            return;
        }
        let count = self.runs.len();
        self.selected = (self.selected + if forward { 1 } else { count - 1 }) % count;
        self.manual_selection = true;
        self.copied = false;
        self.show_log(cx);
        self.scroll.scroll_to_bottom();
    }

    fn task_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = h_flex().px_2().py_1().gap_2().overflow_hidden();
        if let Some(run) = self.runs.get(self.selected) {
            let (status, color) = match run.status {
                Status::Running => ("运行中", Color::Success),
                Status::Paused => ("等待中", Color::Warning),
                Status::Completed => ("工具已完成", Color::Muted),
                Status::Failed => ("工具失败", Color::Error),
                Status::Stopped => ("工具已取消", Color::Muted),
                Status::Exited => ("进程已退出", Color::Muted),
                Status::Disconnected => ("已断开", Color::Warning),
            };
            let source = match run.source {
                Source::Local { pid, .. } => format!("PID {pid}"),
                Source::Agent { .. } => "AI 工具".to_owned(),
            };
            row = row
                .child(Label::new(status).color(color).size(LabelSize::Small))
                .child(Label::new(run.label.clone()).size(LabelSize::Small))
                .child(
                    Label::new(source)
                        .color(Color::Muted)
                        .size(LabelSize::Small),
                )
                .child(
                    div().min_w_0().flex_1().truncate().child(
                        Label::new(run.file.clone().unwrap_or_default())
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    ),
                )
                .when(self.runs.len() > 1, |row| {
                    row.child(
                        IconButton::new("monitor-prev", IconName::ChevronLeft)
                            .tooltip(Tooltip::text("上一个日志来源"))
                            .on_click(cx.listener(|panel, _, _, cx| panel.switch(false, cx))),
                    )
                    .child(
                        Label::new(format!("{} / {}", self.selected + 1, self.runs.len()))
                            .size(LabelSize::Small),
                    )
                    .child(
                        IconButton::new("monitor-next", IconName::ChevronRight)
                            .tooltip(Tooltip::text("下一个日志来源"))
                            .on_click(cx.listener(|panel, _, _, cx| panel.switch(true, cx))),
                    )
                });
        }
        row
    }

    fn rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        range
            .filter_map(|index| {
                let line = self.lines.get(index)?;
                Some(
                    div()
                        .px_3()
                        .h(rems(1.45))
                        .line_height(rems(1.45))
                        .font_buffer(cx)
                        .text_ui(cx)
                        .whitespace_nowrap()
                        .child(line.clone())
                        .into_any_element(),
                )
            })
            .collect()
    }
}

impl Render for TrainingMonitor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.lines.len();
        let hint = if self.roots.is_empty() {
            "请打开已信任、未共享的本地项目文件夹"
        } else if self.runs.is_empty() {
            "等待训练启动，支持识别 AI 命令和当前项目中的训练进程"
        } else {
            "暂无日志，等待 AI 返回输出或训练进程写入项目内的日志文件"
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .overflow_hidden()
            .child(self.controls(cx))
            .child(self.resources(cx))
            .when(!self.runs.is_empty(), |panel| {
                panel.child(self.task_header(cx))
            })
            .child(
                v_flex()
                    .id("training-output")
                    .min_h_0()
                    .flex_1()
                    .relative()
                    .bg(cx.theme().colors().editor_background)
                    .when(count == 0, |area| {
                        area.items_center()
                            .justify_center()
                            .gap_2()
                            .child(Label::new(hint).size(LabelSize::Small).color(Color::Muted))
                            .when(!self.roots.is_empty(), |area| {
                                area.child(
                                    div()
                                        .font_buffer(cx)
                                        .text_ui_sm(cx)
                                        .text_color(cx.theme().colors().text_accent)
                                        .child("python3 -u train.py 2>&1 | tee -a train.log"),
                                )
                            })
                    })
                    .when(count > 0, |area| {
                        area.child(
                            uniform_list("training-logs", count, cx.processor(Self::rows))
                                .size_full()
                                .with_horizontal_sizing_behavior(
                                    gpui::ListHorizontalSizingBehavior::Unconstrained,
                                )
                                .with_width_from_item(
                                    self.lines
                                        .iter()
                                        .enumerate()
                                        .max_by_key(|(_, line)| line.len())
                                        .map(|(index, _)| index),
                                )
                                .track_scroll(&self.scroll),
                        )
                        .custom_scrollbars(
                            ui::Scrollbars::new(ui::ScrollAxes::Both)
                                .tracked_scroll_handle(&self.scroll),
                            window,
                            cx,
                        )
                    }),
            )
    }
}
