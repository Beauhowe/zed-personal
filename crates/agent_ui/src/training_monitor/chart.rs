use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{Bounds, PathBuilder, canvas, fill, point, prelude::*, size};
use ui::prelude::*;

use super::{center::Center, experiments::Experiment, metrics::Metric};

pub(super) fn number(value: f64) -> String {
    if value == 0. {
        return "0".to_owned();
    }
    if !(0.001..100000.).contains(&value.abs()) {
        return format!("{value:.2e}");
    }
    format!("{value:.4}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

#[derive(Clone, Copy)]
struct Domain {
    first: u64,
    last: u64,
    low: f64,
    high: f64,
}

impl Domain {
    fn new(points: impl Iterator<Item = (u64, f64)>) -> Option<Self> {
        let mut domain = Self {
            first: u64::MAX,
            last: 0,
            low: f64::INFINITY,
            high: f64::NEG_INFINITY,
        };
        for (step, value) in points {
            domain.first = domain.first.min(step);
            domain.last = domain.last.max(step);
            domain.low = domain.low.min(value);
            domain.high = domain.high.max(value);
        }
        if domain.first > domain.last {
            return None;
        }
        if domain.low == domain.high {
            let pad = if domain.low == 0. {
                1.
            } else {
                domain.low.abs() * 0.05
            };
            domain.low -= pad;
            domain.high += pad;
        }
        (domain.high > domain.low && (domain.high - domain.low).is_finite()).then_some(domain)
    }

    fn x(self, step: u64) -> f32 {
        if self.first == self.last {
            return 0.5;
        }
        step.saturating_sub(self.first) as f32 / (self.last - self.first) as f32
    }
    fn step(self, position: f32) -> u64 {
        self.first
            .saturating_add(
                ((self.last - self.first) as f64 * f64::from(position.clamp(0., 1.))).round()
                    as u64,
            )
            .min(self.last)
    }
    fn y(self, value: f64) -> f32 {
        ((self.high - value) / (self.high - self.low)) as f32
    }
}

fn nearest(points: &[(u64, f64)], step: u64) -> Option<(u64, f64)> {
    if step < points.first()?.0 || step > points.last()?.0 {
        return None;
    }
    let index = points.partition_point(|p| p.0 < step);
    let next = points.get(index)?;
    let prev = points.get(index.saturating_sub(1))?;
    Some(if next.0 - step <= step - prev.0 {
        *next
    } else {
        *prev
    })
}

pub(super) fn render(
    runs: Vec<Arc<Experiment>>,
    metric: Metric,
    hover: Option<f32>,
    cx: &mut Context<Center>,
) -> impl IntoElement {
    let Some(domain) = Domain::new(
        runs.iter()
            .flat_map(|run| run.series.points(metric).iter().copied()),
    ) else {
        return v_flex()
            .flex_1()
            .justify_center()
            .items_center()
            .gap_2()
            .child(Label::new("暂时没有可绘制的指标"))
            .child(
                Label::new("等待 TensorBoard 标量或带有 step 和指标的训练日志")
                    .color(Color::Muted)
                    .size(LabelSize::Small),
            )
            .into_any_element();
    };
    let colors = [cx.theme().colors().text_accent, cx.theme().status().success];
    let plot_bounds = Rc::new(Cell::new(Bounds::default()));
    let bounds = plot_bounds.clone();
    let lines = runs
        .iter()
        .zip(colors)
        .enumerate()
        .map(|(index, (run, color))| {
            let points = run.series.points(metric);
            let sample = if let Some(pos) = hover {
                nearest(points, domain.step(pos))
            } else {
                points.last().copied()
            };
            let id = if index == 0 { "A" } else { "B" };
            let value = sample
                .map(|(step, value)| format!("{}    ·    Step {step}", number(value)))
                .unwrap_or_else(|| "无数据".to_owned());
            h_flex()
                .gap_2()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .child(div().size(px(9.)).rounded_full().bg(color))
                .child(Label::new(id).color(if index == 0 {
                    Color::Accent
                } else {
                    Color::Success
                }))
                .child(Label::new(value).weight(gpui::FontWeight::MEDIUM))
        })
        .collect::<Vec<_>>();
    let axes_color = cx.theme().colors().border_variant;
    let pointer_color = cx.theme().colors().text_muted;
    let plot = canvas(
        |_, _, _| {},
        move |rect, _, window, _| {
            bounds.set(rect);
            let width = rect.size.width;
            let height = rect.size.height;
            if width <= px(0.) || height <= px(0.) {
                return;
            }
            let x = |t| rect.origin.x + width * t;
            let y = |t| rect.origin.y + height * t;
            for index in 0..=4 {
                let fraction = index as f32 / 4.;
                window.paint_quad(fill(
                    Bounds::new(point(rect.origin.x, y(fraction)), size(width, px(1.))),
                    axes_color,
                ));
                window.paint_quad(fill(
                    Bounds::new(point(x(fraction), rect.origin.y), size(px(1.), height)),
                    axes_color,
                ));
            }
            if let Some(pos) = hover {
                window.paint_quad(fill(
                    Bounds::new(point(x(pos), rect.origin.y), size(px(1.), height)),
                    pointer_color,
                ));
            }
            for (run, color) in runs.iter().zip(colors) {
                let points = run.series.points(metric);
                let location = |(step, value)| point(x(domain.x(step)), y(domain.y(value)));
                if let Some(first) = points.first()
                    && points.len() > 1
                {
                    let mut path = PathBuilder::stroke(px(2.));
                    path.move_to(location(*first));
                    for &sample in points.iter().skip(1) {
                        path.line_to(location(sample));
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
                    }
                }
                let marker = if let Some(pos) = hover {
                    nearest(points, domain.step(pos))
                } else {
                    points.last().copied()
                };
                if let Some(sample) = marker {
                    let p = location(sample);
                    window.paint_quad(
                        fill(
                            Bounds::new(point(p.x - px(3.5), p.y - px(3.5)), size(px(7.), px(7.))),
                            color,
                        )
                        .corner_radii(px(4.)),
                    );
                }
            }
        },
    )
    .size_full();
    let axis = |label: String| Label::new(label).color(Color::Muted).size(LabelSize::Small);
    v_flex()
        .flex_1()
        .min_h_0()
        .gap_2()
        .px_2()
        .py_1()
        .child(h_flex().gap_3().children(lines))
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .gap_2()
                .child(
                    v_flex()
                        .items_end()
                        .h_full()
                        .justify_between()
                        .w(rems(5.))
                        .children((0..=4).map(|i| {
                            axis(number(
                                domain.high - (domain.high - domain.low) * i as f64 / 4.,
                            ))
                        })),
                )
                .child(
                    div()
                        .id("experiment-plot")
                        .flex_1()
                        .h_full()
                        .py_2()
                        .mr_3()
                        .on_mouse_move(cx.listener(
                            move |this, event: &gpui::MouseMoveEvent, _, cx| {
                                let rect = plot_bounds.get();
                                if rect.size.width > px(0.) {
                                    let x = ((event.position.x - rect.origin.x) / rect.size.width)
                                        .clamp(0., 1.);
                                    if this.hover != Some(x) {
                                        this.hover = Some(x);
                                        cx.notify();
                                    }
                                }
                            },
                        ))
                        .on_hover(cx.listener(|this, hovered, _, cx| {
                            if !hovered {
                                this.hover = None;
                                cx.notify();
                            }
                        }))
                        .child(plot),
                ),
        )
        .child(
            h_flex()
                .justify_between()
                .ml(rems(5.5))
                .mr_2()
                .child(axis(domain.first.to_string()))
                .child(axis("训练步数 · Step".to_owned()))
                .child(axis(domain.last.to_string())),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_uses_steps_instead_of_point_indices() {
        let points = [(5, -1.), (8, 2.), (35, 4.)];
        let axis = Domain::new(points.into_iter()).expect("valid points");
        assert_eq!(axis.x(8), 0.1);
        assert_eq!(axis.step(0.5), 20);
        assert_eq!(axis.y(-1.), 1.);
        assert_eq!(nearest(&points, 15), Some((8, 2.)));
        assert_eq!(nearest(&points, 45), None);
        assert_eq!(nearest(&points, 5), Some((5, -1.)));
        let single = Domain::new([(0, 0.)].into_iter()).expect("constant");
        assert_eq!(single.y(0.), 0.5);
        assert_eq!(single.x(0), 0.5);
    }
}
