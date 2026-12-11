use crate::diagnostics::validate_selectors;
use crate::pipeline::FilterPlan;
use crate::relative_time::evaluation_clock;
use crate::{pipeline_help, Pipeline};
use chrono::{DateTime, Utc};

use crate::error::PipelineError;
use crate::model::{OutputEnvelope, OutputShape, PipeStage};
use crate::settings::PipelineSettings;
use crate::verbs::collection::{
    aggregate_envelope, collapse_groups, count_envelope, group_envelope, limit_envelope,
    sort_columns_envelope, sort_whole_envelope, unroll_envelope,
};
use crate::verbs::distinct::{distinct_envelope, distinct_lines};
use crate::verbs::jq::jq_envelope;
use crate::verbs::project::{project_envelope, project_rows_envelope, value_envelope};
use crate::verbs::search::{
    filter_envelope, key_search_envelope, predicate_envelope, truthy_envelope,
    value_search_envelope,
};

impl PipeStage {
    fn apply(&self, lines: Vec<String>, plan: &FilterPlan) -> Result<Vec<String>, PipelineError> {
        self.validate_input_shape(OutputShape::Lines)?;
        match self {
            Self::Grep(_) | Self::ValueSearch(_) => {
                let regex = plan.regex()?;
                Ok(lines
                    .into_iter()
                    .filter(|line| regex.is_match(line))
                    .collect())
            }
            Self::Reject(_) => {
                let regex = plan.regex()?;
                Ok(lines
                    .into_iter()
                    .filter(|line| !regex.is_match(line))
                    .collect())
            }
            Self::Head { count, offset } => {
                Ok(lines.into_iter().skip(*offset).take(*count).collect())
            }
            Self::Tail(count) => {
                let keep_from = lines.len().saturating_sub(*count);
                Ok(lines.into_iter().skip(keep_from).collect())
            }
            Self::Count => Ok(vec![lines.len().to_string()]),
            Self::SortLines { descending } => {
                let mut sorted = lines;
                sorted.sort();
                if *descending {
                    sorted.reverse();
                }
                Ok(sorted)
            }
            Self::Distinct(_) => Ok(distinct_lines(lines)),
            Self::Help(_)
            | Self::SelectorPolicy(_)
            | Self::UnrollInto(_)
            | Self::ProjectRows(_)
            | Self::KeySearch(_)
            | Self::TypedFilter(_)
            | Self::TypedReject(_)
            | Self::Truthy(_)
            | Self::Columns(_)
            | Self::SortColumns(_)
            | Self::Group(_)
            | Self::Aggregate(_)
            | Self::CollapseGroups
            | Self::Unroll(_)
            | Self::Jq(_)
            | Self::Value(_) => unreachable!("line input shape was validated"),
        }
    }
}

pub fn apply_pipeline(
    envelope: OutputEnvelope,
    stages: &[PipeStage],
) -> Result<OutputEnvelope, PipelineError> {
    apply_pipeline_with_settings(envelope, stages, &PipelineSettings::default())
}

pub fn apply_pipeline_with_settings(
    envelope: OutputEnvelope,
    stages: &[PipeStage],
    settings: &PipelineSettings,
) -> Result<OutputEnvelope, PipelineError> {
    Pipeline::from_stages(stages.to_vec())?.apply_with_settings(envelope, settings)
}

pub(crate) fn apply_compiled(
    mut envelope: OutputEnvelope,
    stages: &[PipeStage],
    plans: &[FilterPlan],
    settings: &PipelineSettings,
) -> Result<OutputEnvelope, PipelineError> {
    if let Some(help) = pipeline_help(stages) {
        return Ok(OutputEnvelope::lines(
            help.lines().map(str::to_string).collect(),
        ));
    }
    let now = evaluation_clock(settings.evaluation_time())?;
    let mut settings = settings.clone();
    for (stage, plan) in stages.iter().zip(plans) {
        if let PipeStage::SelectorPolicy(policy) = stage {
            settings = settings.with_missing_selector_policy(*policy);
            continue;
        }
        stage.validate_input_shape(envelope.shape)?;
        validate_selectors(&envelope, stage, plan, &settings)?;
        envelope = apply_semantic_stage(envelope, stage, plan, &settings, now)?;
    }
    Ok(envelope)
}

fn apply_semantic_stage(
    envelope: OutputEnvelope,
    stage: &PipeStage,
    plan: &FilterPlan,
    settings: &PipelineSettings,
    now: DateTime<Utc>,
) -> Result<OutputEnvelope, PipelineError> {
    stage.validate_input_shape(envelope.shape)?;
    if envelope.shape == OutputShape::Lines {
        let lines = envelope
            .value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect::<Vec<_>>();
        if matches!(stage, PipeStage::Count) {
            return Ok(OutputEnvelope::values(vec![serde_json::Value::Number(
                lines.len().into(),
            )]));
        }
        return Ok(OutputEnvelope::lines(stage.apply(lines, plan)?));
    }

    match stage {
        PipeStage::UnrollInto(spec) => {
            unroll_envelope(envelope, spec.selector(), Some(spec.destination()))
        }
        PipeStage::ProjectRows(terms) => project_rows_envelope(envelope, terms),
        PipeStage::Help(_) | PipeStage::SelectorPolicy(_) => {
            unreachable!("handled before execution")
        }
        PipeStage::Grep(_) => filter_envelope(envelope, plan.semantic(), false, settings),
        PipeStage::TypedFilter(predicate) => {
            predicate_envelope(envelope, &predicate.for_evaluation(now)?, false)
        }
        PipeStage::ValueSearch(_) => value_search_envelope(envelope, plan.regex()?, settings),
        PipeStage::KeySearch(_) => key_search_envelope(envelope, plan.regex()?, settings),
        PipeStage::Truthy(selector) => truthy_envelope(envelope, selector.as_ref()),
        PipeStage::Reject(_) => filter_envelope(envelope, plan.semantic(), true, settings),
        PipeStage::TypedReject(predicate) => {
            predicate_envelope(envelope, &predicate.for_evaluation(now)?, true)
        }
        PipeStage::Head { count, offset } => limit_envelope(envelope, *count, *offset, false),
        PipeStage::Tail(count) => limit_envelope(envelope, *count, 0, true),
        PipeStage::Count => count_envelope(&envelope),
        PipeStage::SortLines { descending } => sort_whole_envelope(envelope, *descending),
        PipeStage::Columns(columns) => project_envelope(envelope, columns),
        PipeStage::SortColumns(spec) => sort_columns_envelope(envelope, spec),
        PipeStage::Distinct(spec) => distinct_envelope(envelope, spec),
        PipeStage::Group(keys) => group_envelope(envelope, keys),
        PipeStage::Aggregate(request) => aggregate_envelope(envelope, request),
        PipeStage::CollapseGroups => collapse_groups(&envelope),
        PipeStage::Unroll(selector) => unroll_envelope(envelope, selector, None),
        PipeStage::Jq(expression) => jq_envelope(envelope, expression),
        PipeStage::Value(selector) => value_envelope(&envelope, selector),
    }
}
