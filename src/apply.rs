//! Pure validation and readback logic for an explicit same-type atomic update.
use crate::{Result, compare::same, render};
use ros_env::rcl_interfaces::msg::{Parameter, ParameterValue};
use std::{
    collections::BTreeMap,
    io::{BufRead, Write},
};

type Parameters = BTreeMap<String, ParameterValue>;

pub(super) fn plan(file: &Parameters, live: &Parameters) -> Result<Vec<Parameter>> {
    let mut changes = Vec::new();
    for (name, desired) in file {
        let (desired_kind, _) = render(desired)?;
        let current = live.get(name).ok_or_else(|| {
            format!("parameter {name:?} does not exist on the node; no update sent")
        })?;
        let (current_kind, _) = render(current)?;
        // Native YAML never creates NOT_SET, but also guard the plan itself.
        if desired.type_ == 0 || current.type_ != desired.type_ {
            return Err(format!("parameter {name:?}: type mismatch ({current_kind} -> {desired_kind}); no update sent").into());
        }
        if !same(current, desired) {
            changes.push(Parameter {
                name: name.clone(),
                value: desired.clone(),
            });
        }
    }
    Ok(changes)
}

pub(super) fn write_plan(
    changes: &[Parameter],
    live: &Parameters,
    mut out: impl Write,
) -> Result<()> {
    let rows = changes
        .iter()
        .map(|p| {
            let current = live.get(&p.name).ok_or("missing original value")?;
            let (kind, before) = render(current)?;
            let (_, after) = render(&p.value)?;
            Ok(format!("{:?}\t{kind}\t{before}\t{after}", p.name))
        })
        .collect::<Result<Vec<_>>>()?;
    for row in rows {
        writeln!(out, "{row}")?;
    }
    Ok(())
}

// An explicit affirmative response is required. Empty input and EOF cancel.
pub(super) fn confirm(mut input: impl BufRead, mut out: impl Write, prompt: &str) -> Result<bool> {
    write!(out, "{prompt}")?;
    out.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    let answer = answer.trim();
    Ok(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

pub(super) fn recheck(
    file: &Parameters,
    live: &Parameters,
    values: &[ParameterValue],
) -> Result<()> {
    if file.len() != values.len() {
        return Err("preflight readback count changed; no update sent".into());
    }
    for (name, current) in file.keys().zip(values) {
        let initial = live.get(name).ok_or("missing preflight observation")?;
        if !same(initial, current) {
            return Err(
                format!("parameter {name:?} changed during preflight; no update sent").into(),
            );
        }
    }
    Ok(())
}

pub(super) fn verify(file: &Parameters, values: &[ParameterValue]) -> Result<()> {
    if file.len() != values.len() {
        return Err("unexpected readback count".into());
    }
    for ((name, expected), actual) in file.iter().zip(values) {
        if !same(expected, actual) {
            return Err(
                format!("parameter {name:?} does not match the requested YAML value").into(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boolean(value: bool) -> ParameterValue {
        ParameterValue {
            type_: 1,
            bool_value: value,
            ..Default::default()
        }
    }
    fn text(value: &str) -> ParameterValue {
        ParameterValue {
            type_: 4,
            string_value: value.into(),
            ..Default::default()
        }
    }

    #[test]
    fn confirmation_requires_explicit_yes() {
        for (input, expected) in [
            ("y\n", true),
            (" YES \n", true),
            ("n\n", false),
            ("\n", false),
            ("", false),
            ("yeah\n", false),
        ] {
            let mut prompt = Vec::new();
            assert_eq!(
                confirm(input.as_bytes(), &mut prompt, "Apply these changes? [y/N] ").unwrap(),
                expected
            );
            assert_eq!(prompt.as_slice(), b"Apply these changes? [y/N] ");
        }
    }

    #[test]
    fn only_changed_existing_same_type_entries_are_sent() {
        let file = BTreeMap::from([("a".into(), boolean(true)), ("b".into(), text("012"))]);
        let live = BTreeMap::from([
            ("a".into(), boolean(false)),
            ("b".into(), text("012")),
            ("c".into(), boolean(true)),
        ]);
        let changes = plan(&file, &live).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].name, "a");
        assert!(same(&changes[0].value, &boolean(true)));
        assert!(plan(&file, &file).unwrap().is_empty());
    }

    #[test]
    fn refuse_entire_plan_on_missing_or_wrong_type() {
        let file = BTreeMap::from([("a".into(), boolean(true)), ("b".into(), text("yes"))]);
        let live = BTreeMap::from([("a".into(), boolean(false))]);
        assert!(plan(&file, &live).is_err());
        let live = BTreeMap::from([("a".into(), boolean(false)), ("b".into(), boolean(true))]);
        assert!(plan(&file, &live).is_err());
        let live = BTreeMap::from([
            ("a".into(), boolean(false)),
            ("b".into(), ParameterValue::default()),
        ]);
        assert!(plan(&file, &live).is_err());
    }

    #[test]
    fn recheck_refuses_changed_or_disappeared_file_parameters() {
        let file = BTreeMap::from([("a".into(), boolean(true)), ("b".into(), text("yes"))]);
        let live = BTreeMap::from([("a".into(), boolean(false)), ("b".into(), text("old"))]);
        assert!(recheck(&file, &live, &[boolean(false), text("old")]).is_ok());
        assert!(recheck(&file, &live, &[boolean(true), text("old")]).is_err());
        assert!(recheck(&file, &live, &[boolean(false), ParameterValue::default()]).is_err());
    }

    #[test]
    fn verify_checks_all_names_and_exact_typed_values() {
        let file = BTreeMap::from([("a".into(), boolean(true)), ("b".into(), text("yes"))]);
        assert!(verify(&file, &[boolean(true), text("yes")]).is_ok());
        assert!(verify(&file, &[boolean(true)]).is_err());
        assert!(verify(&file, &[boolean(false), text("yes")]).is_err());
        assert!(verify(&file, &[boolean(true), boolean(true)]).is_err());
    }
}
