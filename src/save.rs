//! Plan reverse-direction updates without changing ROS or adding YAML keys.
use crate::{Result, compare::same};
use ros_env::rcl_interfaces::msg::{Parameter, ParameterValue};
use std::collections::BTreeMap;

type Parameters = BTreeMap<String, ParameterValue>;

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
            let lengths = match value.type_ {
                1..=4 => None,
                6 => Some((
                    original.bool_array_value.len(),
                    value.bool_array_value.len(),
                )),
                7 => Some((
                    original.integer_array_value.len(),
                    value.integer_array_value.len(),
                )),
                8 => Some((
                    original.double_array_value.len(),
                    value.double_array_value.len(),
                )),
                9 => Some((
                    original.string_array_value.len(),
                    value.string_array_value.len(),
                )),
                _ => {
                    return Err(format!(
                        "parameter {name:?}: unsupported save type; file not saved"
                    )
                    .into());
                }
            };
            if lengths.is_some_and(|(old, new)| old == 0 || old != new) {
                return Err(format!(
                    "parameter {name:?}: array length changes are not supported; file not saved"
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
