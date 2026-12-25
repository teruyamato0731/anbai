//! Plan reverse-direction updates without changing ROS or adding YAML keys.
use crate::{Result, compare::same};
use ros_env::rcl_interfaces::msg::{Parameter, ParameterValue};
use std::collections::BTreeMap;

type Parameters = BTreeMap<String, ParameterValue>;

fn array_len(value: &ParameterValue) -> Option<usize> {
    match value.type_ {
        6 => Some(value.bool_array_value.len()),
        7 => Some(value.integer_array_value.len()),
        8 => Some(value.double_array_value.len()),
        9 => Some(value.string_array_value.len()),
        _ => None,
    }
}

pub(super) const RESIZE_WARNING: &str =
    "Array resizing may remove item comments inside the affected array.";

pub(super) fn has_resize(file: &Parameters, changes: &[Parameter]) -> bool {
    changes.iter().any(|change| {
        file.get(&change.name)
            .is_some_and(|original| array_len(original) != array_len(&change.value))
    })
}

pub(super) fn plan(file: &Parameters, live: &Parameters) -> Result<Vec<Parameter>> {
    let mut changes = Vec::new();
    for (name, original) in file {
        let value = live
            .get(name)
            .ok_or_else(|| format!("parameter {name:?} missing on node; file not saved"))?;
        if original.type_ == 0 || value.type_ != original.type_ {
            return Err(format!("parameter {name:?}: type mismatch; file not saved").into());
        }
        if !same(original, value) {
            if !matches!(value.type_, 1..=4 | 6..=9) {
                return Err(
                    format!("parameter {name:?}: unsupported save type; file not saved").into(),
                );
            }
            if array_len(original) == Some(0) || array_len(value) == Some(0) {
                return Err(format!(
                    "parameter {name:?}: empty arrays cannot be saved; file not saved"
                )
                .into());
            }
            changes.push(Parameter {
                name: name.clone(),
                value: value.clone(),
            });
        }
    }
    Ok(changes)
}

pub(super) fn recheck(
    file: &Parameters,
    live: &Parameters,
    values: &[ParameterValue],
) -> Result<()> {
    if file.len() != values.len() {
        return Err("live parameter count changed; file not saved".into());
    }
    for (name, value) in file.keys().zip(values) {
        if !same(live.get(name).ok_or("missing live observation")?, value) {
            return Err(
                format!("parameter {name:?} changed during preflight; file not saved").into(),
            );
        }
    }
    Ok(())
}
