use std::{collections::BTreeMap, sync::LazyLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use util::ResultExt as _;

const POINT_LIMIT: usize = 1_200;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum Metric {
    Reward,
    Loss,
    EpisodeLength,
    LearningRate,
    ValueLoss,
    SurrogateLoss,
    ImaginedReward,
    WorldModelLoss,
    CriticLoss,
    ImaginedReturn,
}

impl Metric {
    pub(super) const ALL: [Self; 10] = [
        Self::Reward,
        Self::Loss,
        Self::EpisodeLength,
        Self::LearningRate,
        Self::ValueLoss,
        Self::SurrogateLoss,
        Self::ImaginedReward,
        Self::WorldModelLoss,
        Self::CriticLoss,
        Self::ImaginedReturn,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Reward => "奖励",
            Self::Loss => "损失",
            Self::EpisodeLength => "回合长度",
            Self::LearningRate => "学习率",
            Self::ValueLoss => "价值损失",
            Self::SurrogateLoss => "代理损失",
            Self::ImaginedReward => "想象奖励",
            Self::WorldModelLoss => "世界模型损失",
            Self::CriticLoss => "评论家损失",
            Self::ImaginedReturn => "想象回报",
        }
    }

    pub(super) fn from_tag(tag: &str) -> Option<Self> {
        // Match complete tags. RSL-RL also writes the same reward against
        // elapsed seconds (/time), and many unrelated reward components.
        let tag = tag.trim().to_ascii_lowercase();
        let tag = tag.strip_prefix("train/").unwrap_or(&tag);
        Some(match tag {
            "reward"
            | "mean_reward"
            | "mean reward"
            | "episode_reward_mean"
            | "mean_episode_reward"
            | "rollout/ep_rew_mean" => Self::Reward,
            "loss" | "train_loss" | "mean loss" | "total loss" | "total_loss" | "loss/total" => {
                Self::Loss
            }
            "mean episode length"
            | "mean_episode_length"
            | "episode_length"
            | "episode length"
            | "episode_len_mean"
            | "rollout/ep_len_mean" => Self::EpisodeLength,
            "learning rate" | "learning_rate" | "lr" | "loss/learning_rate" => Self::LearningRate,
            "loss/value"
            | "loss/value_function"
            | "value_loss"
            | "value loss"
            | "mean value loss"
            | "mean value_function loss"
            | "mean value function loss"
            | "value_function_loss" => Self::ValueLoss,
            "loss/surrogate" | "surrogate_loss" | "surrogate loss" | "mean surrogate loss" => {
                Self::SurrogateLoss
            }
            "imagined reward / step" | "imagined_reward" => Self::ImaginedReward,
            "world model loss" | "world_model_loss" | "wm_loss" => Self::WorldModelLoss,
            "critic loss" | "critic_loss" | "loss/critic" => Self::CriticLoss,
            "imagined return" | "imagined_return" => Self::ImaginedReturn,
            _ => return None,
        })
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize, PartialEq)]
struct Curve {
    points: Vec<(u64, f64)>,
    level: u32,
}

impl Curve {
    // Stable multiplicative sampling gives each step a fixed priority across
    // overlapping snapshots, including logs recorded every 50 or 100 steps.
    // Unlike repeatedly thinning by index, it preserves the early run.
    fn keep(step: u64, level: u32) -> bool {
        step.wrapping_mul(0x9e37_79b9_7f4a_7c15).leading_zeros() >= level
    }

    fn thin(&mut self, level: u32) {
        self.level = level;
        let first = self.points.first().map(|point| point.0);
        let last = self.points.last().map(|point| point.0);
        self.points.retain(|&(step, _)| {
            Some(step) == first || Some(step) == last || Self::keep(step, level)
        });
    }

    fn add(&mut self, step: u64, value: f64) {
        let position = if self.points.last().is_none_or(|point| point.0 < step) {
            self.points.len()
        } else {
            match self.points.binary_search_by_key(&step, |point| point.0) {
                Ok(index) => {
                    if let Some(point) = self.points.get_mut(index) {
                        point.1 = value;
                    }
                    return;
                }
                Err(index) => index,
            }
        };
        if position == 0 || position == self.points.len() {
            let has_both_ends = self.points.len() >= 2;
            let edge = if position == 0 {
                self.points.first_mut()
            } else {
                self.points.last_mut()
            };
            if has_both_ends
                && let Some(point) = edge
                && !Self::keep(point.0, self.level)
            {
                *point = (step, value);
                return;
            }
        } else if !Self::keep(step, self.level) {
            return;
        }
        self.points.insert(position, (step, value));
        while self.points.len() > POINT_LIMIT {
            self.thin(self.level.saturating_add(1));
        }
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(try_from = "BTreeMap<Metric, Curve>")]
pub(super) struct Series(BTreeMap<Metric, Curve>);

impl TryFrom<BTreeMap<Metric, Curve>> for Series {
    type Error = &'static str;

    fn try_from(curves: BTreeMap<Metric, Curve>) -> Result<Self, Self::Error> {
        for curve in curves.values() {
            if curve.level > 64
                || curve.points.is_empty()
                || curve.points.len() > POINT_LIMIT
                || !curve.points.iter().all(|point| point.1.is_finite())
                || !curve
                    .points
                    .iter()
                    .map(|point| point.0)
                    .is_sorted_by(|a, b| a < b)
            {
                return Err("Invalid training metric series");
            }
        }
        Ok(Self(curves))
    }
}

static FIELD: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?ix-u)
        (?:^|[\s|,;\[\]])(
            learning\s+iteration | global\s+step | learning\s+rate
            | imagined\s+reward\s*/\s*step | imagined\s+return
            | world\s+model\s+loss | mean\s+reward | (?:mean\s+)?episode\s+length
            | (?:mean\s+)?(?:value(?:(?:_|\s+)function)?|surrogate|critic|total)\s+loss
            | mean\s+loss | [a-z_][a-z0-9_./-]*
        )
        (?:\s*[:=]\s*|\s+)
        ([-+]?(?:[0-9]+(?:,[0-9]{3})*(?:\.[0-9]*)?|\.[0-9]+)(?:e[-+]?[0-9]+)?)
    ",
    )
    .log_err()
});

impl Series {
    pub(super) fn add(&mut self, metric: Metric, step: u64, value: f64) {
        if value.is_finite() {
            self.0.entry(metric).or_default().add(step, value);
        }
    }

    pub(super) fn points(&self, metric: Metric) -> &[(u64, f64)] {
        self.0
            .get(&metric)
            .map_or(&[], |curve| curve.points.as_slice())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn merge(&mut self, other: &Self) {
        if self.is_empty() {
            self.clone_from(other);
            return;
        }
        for (&metric, incoming) in &other.0 {
            let curve = self.0.entry(metric).or_default();
            if incoming.level > curve.level {
                curve.thin(incoming.level);
            }
            for &(step, value) in &incoming.points {
                curve.add(step, value);
            }
        }
    }

    pub(super) fn ingest(&mut self, text: &str) {
        let Some(pattern) = FIELD.as_ref() else {
            return;
        };
        // Never carry an iteration across snapshots. The new tail can begin
        // halfway through an earlier report, before the first visible header.
        let mut step = None;
        let mut metrics = Vec::new();
        for line in text.lines().map(str::trim) {
            if line.starts_with('{') {
                step = None;
                if let Ok(Value::Object(record)) = serde_json::from_str(line) {
                    self.json_record(&record);
                }
                continue;
            }
            let mut explicit_step = false;
            for field in pattern.captures_iter(line) {
                let (Some(name), Some(number)) = (field.get(1), field.get(2)) else {
                    continue;
                };
                if line
                    .get(number.end()..)
                    .and_then(|suffix| suffix.chars().next())
                    .is_some_and(|c| !c.is_whitespace() && !",;|/])".contains(c))
                {
                    continue;
                }
                let tag = name.as_str().to_ascii_lowercase();
                let value = number.as_str().replace(',', "");
                match tag.as_str() {
                    "learning iteration" | "iteration" | "iter" | "it" | "global_step"
                    | "global step" | "step" => {
                        step = value.parse().ok();
                        explicit_step = true;
                    }
                    "epoch" if !explicit_step => step = value.parse().ok(),
                    _ => {
                        if let Some(metric) = Metric::from_tag(&tag)
                            && let Ok(value) = value.parse::<f64>()
                        {
                            metrics.push((metric, value));
                        }
                    }
                }
            }
            if let Some(step) = step {
                for &(metric, value) in &metrics {
                    self.add(metric, step, value);
                }
            }
            metrics.clear();
        }
    }

    fn json_record(&mut self, record: &serde_json::Map<String, Value>) {
        let Some(step) = ["global_step", "step", "iteration", "iter", "it", "epoch"]
            .iter()
            .find_map(|key| record.get(*key)?.as_u64())
        else {
            return;
        };
        for values in [
            Some(record),
            record.get("metrics").and_then(Value::as_object),
        ]
        .into_iter()
        .flatten()
        {
            for (tag, value) in values {
                if let Some(value) = value.as_f64()
                    && let Some(metric) = Metric::from_tag(tag)
                {
                    self.add(metric, step, value);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tensorboard_tags_keep_distinct_metrics_and_exclude_time_axes() {
        for (tag, metric) in [
            ("Train/mean_reward", Metric::Reward),
            ("train/loss", Metric::Loss),
            ("Train/mean_episode_length", Metric::EpisodeLength),
            ("Loss/learning_rate", Metric::LearningRate),
            ("Loss/value", Metric::ValueLoss),
            ("Loss/surrogate", Metric::SurrogateLoss),
            ("train/wm_loss", Metric::WorldModelLoss),
            ("train/imagined_reward", Metric::ImaginedReward),
            ("train/imagined_return", Metric::ImaginedReturn),
            ("train/critic_loss", Metric::CriticLoss),
        ] {
            assert_eq!(Metric::from_tag(tag), Some(metric));
        }
        for tag in [
            "Train/mean_reward/time",
            "Train/mean_episode_length/time",
            "Episode_Reward/upright",
            "Loss/entropy",
            "validation/loss",
            "time/minutes",
        ] {
            assert_eq!(Metric::from_tag(tag), None);
        }
    }

    #[test]
    fn overlapping_iteration_snapshots_replace_the_same_step() {
        let mut series = Series::default();
        let report = "  Learning iteration 0/12000\nMean reward: -2.5\nMean episode length: 128.0\n\
                      Mean value_function loss: 0.03\nMean surrogate loss: -0.12";
        series.ingest(report);
        series.ingest(report);
        series.ingest("Mean reward: 999\nLearning iteration 1/12000\nMean reward: 0.2");
        series.ingest("Learning iteration 1/12000\nMean reward: 0.25\nMean episode length: 155");
        assert_eq!(series.points(Metric::Reward), &[(0, -2.5), (1, 0.25)]);
        assert_eq!(
            series.points(Metric::EpisodeLength),
            &[(0, 128.), (1, 155.)]
        );
        assert_eq!(series.points(Metric::ValueLoss), &[(0, 0.03)]);
        assert_eq!(series.points(Metric::SurrogateLoss), &[(0, -0.12)]);
    }

    #[test]
    fn supermimic_pretty_and_compact_reports_ignore_component_rewards() {
        let mut series = Series::default();
        series.ingest("SuperMimic | task | Iteration 2,345 / 40,000\n\
            World model loss:      1,230.5\nCritic loss: 8.1e-4\nImagined return: 5.1\n\
            Imagined reward / step: 0.3\nLR world model / Actor / Critic: 2.0e-4 / 6.0e-5 / 2.0e-4\n\
            it 2350/40000 | stage policy | wm_loss 0.4 | critic_loss 0.05 | imagined_reward -0.2 | Episode_Reward/upright 9");
        assert_eq!(
            series.points(Metric::WorldModelLoss),
            &[(2345, 1230.5), (2350, 0.4)]
        );
        assert_eq!(
            series.points(Metric::CriticLoss),
            &[(2345, 8.1e-4), (2350, 0.05)]
        );
        assert_eq!(
            series.points(Metric::ImaginedReward),
            &[(2345, 0.3), (2350, -0.2)]
        );
        assert_eq!(series.points(Metric::ImaginedReturn), &[(2345, 5.1)]);
        assert!(series.points(Metric::Reward).is_empty());
        assert!(series.points(Metric::LearningRate).is_empty());
    }

    #[test]
    fn structured_and_inline_steps_are_order_independent() -> anyhow::Result<()> {
        let mut series = Series::default();
        series.ingest(
            r#"{"loss":1.5,"step":14,"metrics":{"lr":0.125},"name":"private"}
                        loss=0.5 step=12 lr=1e-4
                        epoch 2 step=13 loss=.25
                        {"step":14,"loss":1.25,"epoch":1}"#,
        );
        assert_eq!(
            series.points(Metric::Loss),
            &[(12, 0.5), (13, 0.25), (14, 1.25)]
        );
        assert_eq!(
            series.points(Metric::LearningRate),
            &[(12, 1e-4), (14, 0.125)]
        );
        let encoded = serde_json::to_string(&series)?;
        assert!(!encoded.contains("private"));
        assert_eq!(serde_json::from_str::<Series>(&encoded)?, series);
        Ok(())
    }

    #[test]
    fn unanchored_missing_or_nonfinite_values_are_not_invented() {
        let mut series = Series::default();
        series.ingest("loss=0.5\nstep=4 loss=nan lr=1e999 reward=1.2e-\nstep=-5 loss=2");
        series.ingest(r#"{"epoch":1,"loss":null,"message":"step=7 loss=5"}"#);
        series.add(Metric::Loss, 3, f64::INFINITY);
        series.add(Metric::Loss, 4, f64::NAN);
        assert!(series.is_empty());
    }

    #[test]
    fn malformed_archives_cannot_break_the_chart_step_order() {
        for json in [
            r#"{"Reward":{"points":[[10,1],[9,2]],"level":0}}"#,
            r#"{"Loss":{"points":[[3,1],[3,2]],"level":0}}"#,
            r#"{"Loss":{"points":[],"level":0}}"#,
        ] {
            assert!(serde_json::from_str::<Series>(json).is_err());
        }
    }

    #[test]
    fn long_series_retains_both_ends_and_is_stable_under_replay_and_merge() {
        let mut series = Series::default();
        let replay = |series: &mut Series| {
            for index in 0..50_000 {
                series.add(Metric::Reward, 3 + 50 * index, index as f64);
            }
        };
        replay(&mut series);
        let points = series.points(Metric::Reward);
        assert!(points.len() <= POINT_LIMIT);
        assert_eq!(points.first(), Some(&(3, 0.)));
        assert_eq!(points.last(), Some(&(2_499_953, 49_999.)));
        assert!(
            points
                .iter()
                .map(|point| point.0)
                .is_sorted_by(|a, b| a < b)
        );
        assert!(points.iter().filter(|point| point.0 < 250_000).count() > 30);
        let mut merged = Series::default();
        merged.merge(&series);
        assert_eq!(merged, series);
        replay(&mut merged);
        assert_eq!(merged, series);
        let mut changes = Series::default();
        changes.add(Metric::Loss, 42, 1.);
        changes.add(Metric::Reward, 3, 0.5);
        merged.merge(&changes);
        assert_eq!(merged.points(Metric::Loss), &[(42, 1.)]);
        assert_eq!(merged.points(Metric::Reward).first(), Some(&(3, 0.5)));
    }
}
