use super::{Tone, tone_fg, usage_tone};
use nsh_base::{
    plot::{
        BandScale, BarCornerRadii, ColorScale, Curve, DotRadius, OrdinalScale, Scale, area, bar,
        dot, grid, line, plot,
    },
    progress, theme,
};
use nsh_core::{
    element::{RowAccessor, RowText, Rows},
    prelude::*,
};

pub(crate) fn meter(
    label: impl IntoReactive<SharedString> + 'static,
    pct: impl Fn() -> f64 + Copy + 'static,
    height: f32,
) -> impl IntoElement {
    let label = label.into_reactive();
    progress()
        .w_full()
        .min_w(px(0.0))
        .accessibility_label(move || Some(label.get()))
        .value(move || pct() as f32)
        .track_style(move |s| {
            s.w_full()
                .h(px(height))
                .rounded(px(height))
                .overflow_hidden()
                .bg(theme().muted)
        })
        .indicator_style(move |s| {
            s.h(px(height))
                .rounded(px(height))
                .bg(tone_fg(usage_tone(pct())))
        })
}

fn percent_scale() -> Scale {
    Scale::Linear {
        domain: Some([0.0, 100.0]),
        reverse: false,
    }
}

pub(crate) fn sparkline(hist: Signal<Vec<f64>>, label: String, cpu: bool) -> impl IntoElement {
    let color = move || {
        if cpu {
            theme().primary
        } else {
            tone_fg(Tone::Success)
        }
    };
    plot()
        .w_full()
        .min_w(px(0.0))
        .h(px(56.0))
        .accessibility_label(label)
        .data(move || hist.with(|v| Rows::from_columns(v.len(), [("usage".into(), v.clone())])))
        .y(RowAccessor::key("usage"))
        .y_scale(percent_scale())
        .child(
            grid()
                .y(vec![25.0, 50.0, 75.0])
                .stroke_color(move || theme().border),
        )
        .child(
            area()
                .curve(Curve::Linear)
                .fill_color(move || color().opacity(0.1)),
        )
        .child(
            line()
                .curve(Curve::Linear)
                .stroke_width(px(1.8))
                .stroke_color(color),
        )
        .child(when(
            move || hist.with(Vec::len) == 1,
            move || dot().r(DotRadius::from(px(2.5))).fill_color(color),
        ))
}

// A missing measurement keeps its horizontal slot. NSH skips NaN marks.
fn bar_rows(values: Vec<f64>) -> Rows {
    let tones = values
        .iter()
        .map(|&pct| match usage_tone(pct) {
            Tone::Danger => 2.0,
            Tone::Warning => 1.0,
            _ => 0.0,
        })
        .collect();
    Rows::from_columns(
        values.len(),
        [("usage".into(), values), ("tone".into(), tones)],
    )
}

pub(super) fn usage_bars(
    label: String,
    values: impl Fn() -> Vec<f64> + 'static,
    height: f32,
    hover: Signal<Option<u32>>,
) -> impl IntoElement {
    let mut bands = BandScale::default();
    bands.padding_inner = Percentage(0.18);
    bands.max_band_width = Some(px(18.0));
    plot()
        .w_full()
        .min_w(px(0.0))
        .h(px(height))
        .accessibility_label(label)
        .data(move || bar_rows(values()))
        .y(RowAccessor::key("usage"))
        .x_scale(Scale::Band(bands))
        .y_scale(percent_scale())
        .color_scale(move || {
            let colors = [Tone::Success, Tone::Warning, Tone::Danger].map(|tone| {
                let color = tone_fg(tone);
                if dark() { color.dark } else { color.light }
            });
            Some(ColorScale::Ordinal(OrdinalScale::new(
                ["0", "1", "2"],
                colors,
            )))
        })
        .on_hover_change(move |index: &Option<u32>| hover.set(*index))
        .child(
            grid()
                .y(vec![25.0, 50.0, 75.0])
                .stroke_color(move || theme().border),
        )
        .child(
            bar()
                .color(RowText::key("tone"))
                .corner_radii(BarCornerRadii::all(px(1.5)))
                .inactive_opacity(Percentage(0.5)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_samples_keep_their_slot_and_thresholds_are_inclusive() {
        let rows = bar_rows(vec![0.0, 74.9, 75.0, 89.9, 90.0, f64::NAN, 100.0]);
        assert!(rows.column("usage").unwrap()[5].is_nan());
        assert_eq!(rows.column("tone").unwrap(), &[0., 0., 1., 1., 2., 0., 2.]);
    }
}
