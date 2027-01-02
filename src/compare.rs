//! Human-readable comparison; does not write files or call set-parameter services.
use crate::{Result, native::Value, preview, render};
use ros_env::rcl_interfaces::msg::ParameterValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::Path,
};

type Parameters = BTreeMap<String, ParameterValue>;

pub(super) fn read_tui_file(
    path: &Path,
    target: &str,
) -> Result<(Parameters, bool, BTreeMap<String, String>)> {
    let (values, effective, origins) = preview::read_tui_file(path, target)?;
    let values = values
        .into_iter()
        .map(|(name, value)| Ok((name, into_ros(value)?)))
        .collect::<Result<_>>()?;
    Ok((values, effective, origins))
}

pub(super) fn read_effective_file(path: &Path, target: &str) -> Result<Parameters> {
    preview::read_effective_file(path, target)?
        .into_iter()
        .map(|(name, value)| Ok((name, into_ros(value)?)))
        .collect()
}

pub(super) fn into_ros(value: Value) -> Result<ParameterValue> {
    let mut result = ParameterValue::default();
    match value {
        Value::Bool(v) => {
            result.type_ = 1;
            result.bool_value = v;
        }
        Value::Int(v) => {
            result.type_ = 2;
            result.integer_value = v;
        }
        Value::Double(v) => {
            result.type_ = 3;
            result.double_value = f64::from_bits(v);
        }
        Value::String(v) => {
            result.type_ = 4;
            result.string_value = v;
        }
        Value::Array(kind, values) => {
            result.type_ = u8::try_from(kind)?;
            match kind {
                6 => {
                    result.bool_array_value = values
                        .into_iter()
                        .map(|v| {
                            if let Value::Bool(v) = v {
                                Ok(v)
                            } else {
                                Err("invalid boolean array")
                            }
                        })
                        .collect::<std::result::Result<_, _>>()?
                }
                7 => {
                    result.integer_array_value = values
                        .into_iter()
                        .map(|v| {
                            if let Value::Int(v) = v {
                                Ok(v)
                            } else {
                                Err("invalid integer array")
                            }
                        })
                        .collect::<std::result::Result<_, _>>()?
                }
                8 => {
                    result.double_array_value = values
                        .into_iter()
                        .map(|v| {
                            if let Value::Double(v) = v {
                                Ok(f64::from_bits(v))
                            } else {
                                Err("invalid double array")
                            }
                        })
                        .collect::<std::result::Result<_, _>>()?
                }
                9 => {
                    result.string_array_value = values
                        .into_iter()
                        .map(|v| {
                            if let Value::String(v) = v {
                                Ok(v)
                            } else {
                                Err("invalid string array")
                            }
                        })
                        .collect::<std::result::Result<_, _>>()?
                }
                _ => return Err("unsupported array type".into()),
            }
        }
    }
    Ok(result)
}

// Compare only the active field of a ROS message. Compare doubles by bits:
// signed zero stays distinct; no tolerance can hide an actual file/runtime difference.
pub(super) fn same(a: &ParameterValue, b: &ParameterValue) -> bool {
    a.type_ == b.type_
        && match a.type_ {
            0 => true,
            1 => a.bool_value == b.bool_value,
            2 => a.integer_value == b.integer_value,
            3 => a.double_value.to_bits() == b.double_value.to_bits(),
            4 => a.string_value == b.string_value,
            5 => a.byte_array_value == b.byte_array_value,
            6 => a.bool_array_value == b.bool_array_value,
            7 => a.integer_array_value == b.integer_array_value,
            8 => a
                .double_array_value
                .iter()
                .map(|v| v.to_bits())
                .eq(b.double_array_value.iter().map(|v| v.to_bits())),
            9 => a.string_array_value == b.string_array_value,
            _ => false,
        }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Same,
    Different,
    TypeMismatch,
    FileOnly,
    LiveOnly,
}

impl Status {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Different => "different",
            Self::TypeMismatch => "type_mismatch",
            Self::FileOnly => "file_only",
            Self::LiveOnly => "live_only",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Field {
    pub(super) kind: &'static str,
    pub(super) value: String,
}

fn format_field(field: Option<&Field>) -> String {
    field.map_or_else(
        || "-".into(),
        |field| format!("{}:{}", field.kind, field.value),
    )
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ComparisonRow {
    pub(super) name: String,
    pub(super) status: Status,
    pub(super) file: Option<Field>,
    pub(super) live: Option<Field>,
    // Verified wildcard source selector; None also covers absent / unknown.
    pub(super) origin: Option<String>,
}

// Keep the comparison typed and shared between CLI and TUI. No parsing of
// CLI output, and validate every parameter before either consumer sees rows.
pub(super) fn comparison_rows(file: &Parameters, live: &Parameters) -> Result<Vec<ComparisonRow>> {
    let names: BTreeSet<_> = file.keys().chain(live.keys()).collect();
    let field = |value: Option<&ParameterValue>| -> Result<Option<Field>> {
        value
            .map(|value| {
                let (kind, value) = render(value)?;
                Ok(Field { kind, value })
            })
            .transpose()
    };
    names
        .into_iter()
        .map(|name| {
            let a = file.get(name);
            let b = live.get(name);
            let status = match (a, b) {
                (Some(a), Some(b)) if a.type_ != b.type_ => Status::TypeMismatch,
                (Some(a), Some(b)) if same(a, b) => Status::Same,
                (Some(_), Some(_)) => Status::Different,
                (Some(_), None) => Status::FileOnly,
                (None, Some(_)) => Status::LiveOnly,
                (None, None) => unreachable!(),
            };
            Ok(ComparisonRow {
                name: (*name).clone(),
                status,
                file: field(a)?,
                live: field(b)?,
                origin: None,
            })
        })
        .collect()
}

pub(super) fn write_comparison(
    file: &Parameters,
    live: &Parameters,
    differences_only: bool,
    mut out: impl Write,
) -> Result<()> {
    for row in comparison_rows(file, live)? {
        if !differences_only || row.status != Status::Same {
            writeln!(
                out,
                "{:?}\t{}\t{}\t{}",
                row.name,
                row.status.label(),
                format_field(row.file.as_ref()),
                format_field(row.live.as_ref())
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_active_fields_and_exact_real_bits() {
        let a = into_ros(Value::Double(0.0f64.to_bits())).unwrap();
        let mut b = into_ros(Value::Double((-0.0f64).to_bits())).unwrap();
        assert!(!same(&a, &b));
        b.double_value = 0.0;
        b.integer_value = 42; // inactive, deliberately inconsistent
        assert!(same(&a, &b));
        assert!(!same(&a, &into_ros(Value::Int(0)).unwrap()));
    }

    #[test]
    fn arrays_compare_type_length_and_each_value() {
        let a = into_ros(Value::Array(8, vec![Value::Double(1.0f64.to_bits())])).unwrap();
        let b = into_ros(Value::Array(
            8,
            vec![
                Value::Double(1.0f64.to_bits()),
                Value::Double(2.0f64.to_bits()),
            ],
        ))
        .unwrap();
        let c = into_ros(Value::Array(7, vec![Value::Int(1)])).unwrap();
        assert!(!same(&a, &b));
        assert!(!same(&a, &c));
        assert!(same(&a, &a));
    }

    #[test]
    fn differences_only_omits_all_equal_rows() {
        let file = BTreeMap::from([("a".into(), into_ros(Value::Bool(true)).unwrap())]);
        let mut out = Vec::new();
        write_comparison(&file, &file, true, &mut out).unwrap();
        assert!(out.is_empty());
        write_comparison(&file, &file, false, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "\"a\"\tsame\tbool:true\tbool:true\n"
        );
    }

    #[test]
    fn no_partial_output_if_a_ros_type_is_unknown() {
        let file = BTreeMap::from([("a".into(), into_ros(Value::Bool(true)).unwrap())]);
        let live = BTreeMap::from([(
            "z".into(),
            ParameterValue {
                type_: 255,
                ..Default::default()
            },
        )]);
        let mut out = Vec::new();
        assert!(write_comparison(&file, &live, true, &mut out).is_err());
        assert!(out.is_empty());
    }
}
