use crate::{
    Result,
    native::{self, Value},
    valid_fqn,
};
use ros_env::rcl_interfaces::msg::Parameter;
use oneyaml::{Document, NodeKind, NodeRef, ScalarStyle};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File},
    io::{Read, Write},
    ops::Range,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: usize = 1024 * 1024;
const MAX_DEPTH: usize = 32;

struct Location {
    span: Range<usize>,
    style: Option<ScalarStyle>,
}
type Origins = BTreeMap<String, BTreeMap<String, Location>>;
type Values = BTreeMap<String, BTreeMap<String, Value>>;

fn guard(node: NodeRef<'_>) -> Result<()> {
    if node.anchor().is_some()
        || node.tag()?.is_some()
        || matches!(node.kind(), NodeKind::Alias | NodeKind::Error)
    {
        return Err("anchors, aliases, tags and invalid nodes are not supported".into());
    }
    // Native ROS strings are NUL-terminated. Refuse decoded embedded NUL.
    if node.as_str().is_some_and(|value| value.contains('\0')) {
        return Err("NUL in decoded scalar is not supported".into());
    }
    Ok(())
}

fn mapping(node: NodeRef<'_>) -> Result<Vec<(String, NodeRef<'_>)>> {
    guard(node)?;
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for (key, value) in node.as_mapping().ok_or("expected a mapping")?.iter() {
        guard(key)?;
        guard(value)?;
        let scalar = key.as_scalar().ok_or("expected a scalar key")?;
        if scalar.style() != ScalarStyle::Plain {
            return Err("only plain keys are supported".into());
        }
        let key = key.as_str().ok_or("expected a string key")?.into_owned();
        if !seen.insert(key.clone()) {
            return Err("duplicate mapping key".into());
        }
        result.push((key, value));
    }
    Ok(result)
}

fn parameter_key(key: &str) -> bool {
    key.split('.').all(|part| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn flatten(
    node: NodeRef<'_>,
    prefix: &str,
    depth: usize,
    out: &mut BTreeMap<String, Location>,
) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err("parameter nesting is too deep".into());
    }
    for (key, value) in mapping(node)? {
        if !parameter_key(&key) {
            return Err("unsupported parameter key".into());
        }
        let name = if prefix.is_empty() {
            key
        } else {
            format!("{prefix}.{key}")
        };
        if value.kind() == NodeKind::Mapping {
            flatten(value, &name, depth + 1, out)?;
            continue;
        }
        let style = match value.kind() {
            NodeKind::Scalar => Some(value.as_scalar().ok_or("invalid scalar")?.style()),
            NodeKind::Sequence => {
                let sequence = value.as_sequence().ok_or("invalid sequence")?;
                if sequence.is_empty() {
                    return Err("empty array outside preview subset".into());
                }
                for member in sequence.iter() {
                    guard(member)?;
                    if member.kind() != NodeKind::Scalar {
                        return Err("nested array outside preview subset".into());
                    }
                }
                None
            }
            _ => return Err("unsupported parameter source".into()),
        };
        let span = value.span();
        if out
            .insert(
                name,
                Location {
                    span: span.start..span.end,
                    style,
                },
            )
            .is_some()
        {
            return Err("ambiguous flattened parameter origin".into());
        }
    }
    Ok(())
}

fn origins(source: &str) -> Result<Origins> {
    if source.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with('%') || line.starts_with("---") || line.starts_with("...")
    }) {
        return Err("YAML directives and document markers are outside the preview subset".into());
    }
    let doc = Document::parse(source)?;
    let mut result = BTreeMap::new();
    for (node, value) in mapping(doc.root().ok_or("missing YAML document")?)? {
        if !valid_fqn(&node) {
            return Err("only exact fully qualified node selectors are supported".into());
        }
        let fields = mapping(value)?;
        let [(key, params)] = fields.as_slice() else {
            return Err("expected only ros__parameters for each node".into());
        };
        if key != "ros__parameters" {
            return Err("expected ros__parameters".into());
        }
        let mut names = BTreeMap::new();
        flatten(*params, "", 0, &mut names)?;
        if names.is_empty() {
            return Err("empty parameter mapping".into());
        }
        result.insert(node, names);
    }
    if result.is_empty() {
        return Err("empty parameter document".into());
    }
    Ok(result)
}

fn canonical_plain(token: &str) -> bool {
    if matches!(token, "true" | "false") {
        return true;
    }
    let token = token.strip_prefix('-').unwrap_or(token);
    let (integer, fraction) = token
        .split_once('.')
        .map_or((token, None), |(a, b)| (a, Some(b)));
    !integer.is_empty()
        && (integer == "0" || !integer.starts_with('0'))
        && integer.bytes().all(|b| b.is_ascii_digit())
        && fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

fn replace(source: &str, location: &Location, token: &str) -> Result<String> {
    let style = location
        .style
        .ok_or("only existing scalar values can be edited")?;
    let old = source
        .get(location.span.clone())
        .ok_or("invalid source span")?;
    if old.contains(['\r', '\n'])
        || token.contains(['\r', '\n'])
        || token.is_empty()
        || token.len() > MAX_BYTES
    {
        return Err("only single-line scalar tokens are supported".into());
    }
    let doc = Document::parse(token)?;
    let root = doc.root().ok_or("missing replacement scalar")?;
    guard(root)?;
    let new_style = root
        .as_scalar()
        .ok_or("replacement must be a scalar")?
        .style();
    if root.span().start != 0 || root.span().end != token.len() || new_style != style {
        return Err("replacement must be one scalar with the original quoting style".into());
    }
    match style {
        ScalarStyle::Plain if canonical_plain(old) && canonical_plain(token) => (),
        ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => (),
        _ => {
            return Err(
                "only canonical decimal, boolean and quoted string edits are supported".into(),
            );
        }
    }
    let mut candidate = source.to_owned();
    candidate.replace_range(location.span.clone(), token);
    if candidate.len() > MAX_BYTES {
        return Err("candidate too large".into());
    }
    Ok(candidate)
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Result<Self> {
        let name = format!(
            "anbai-preview-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        let path = std::env::temp_dir().join(name);
        // Fresh directory, no reuse and no access by other users.
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        // Only these two files, inside the exclusive directory we created.
        let _ = fs::remove_file(self.0.join("before.yaml"));
        let _ = fs::remove_file(self.0.join("after.yaml"));
        let _ = fs::remove_dir(&self.0);
    }
}

fn typed(path: &Path, origins: &Origins) -> Result<Values> {
    let mut maps = BTreeMap::new();
    for (node, names) in origins {
        let values = native::read(path, node)?;
        if !names.keys().eq(values.keys()) {
            return Err("source and ROS parameter names disagree".into());
        }
        maps.insert(node.clone(), values);
    }
    Ok(maps)
}

fn read_source(path: &Path) -> Result<String> {
    // Read a bounded, single snapshot. Parse the same snapshot, not the live source.
    if !fs::metadata(path)?.is_file() {
        return Err("YAML source must be a regular file".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err("YAML file too large".into());
    }
    let source = String::from_utf8(bytes)?;
    if source.contains('\0') {
        return Err("NUL in YAML source".into());
    }
    Ok(source)
}

pub(super) fn read_file(path: &Path, node: &str) -> Result<BTreeMap<String, Value>> {
    read_text(&read_source(path)?, node)
}

pub(super) fn read_text(source: &str, node: &str) -> Result<BTreeMap<String, Value>> {
    let origins = origins(source)?;
    if !origins.contains_key(node) {
        return Err("target node not found in YAML".into());
    }
    let scratch = Scratch::new()?;
    let snapshot = scratch.0.join("before.yaml");
    fs::write(&snapshot, source)?;
    typed(&snapshot, &origins)?.remove(node).ok_or_else(|| "target node not found".into())
}

// Render only supported ROS scalars; the native parser must reproduce every
// exact typed value before any candidate can be committed.
fn save_token(value: &Value, location: &Location) -> Result<String> {
    match (value, location.style) {
        (Value::Bool(v), Some(ScalarStyle::Plain)) => Ok(v.to_string()),
        (Value::Int(v), Some(ScalarStyle::Plain)) => Ok(v.to_string()),
        (Value::Double(bits), Some(ScalarStyle::Plain)) => {
            let value = f64::from_bits(*bits);
            if !value.is_finite() { return Err("non-finite double cannot be saved".into()); }
            // Display emits the round-trip decimal without exponent notation.
            let mut token = value.to_string();
            if !token.contains('.') { token.push_str(".0"); }
            Ok(token)
        }
        (Value::String(s), Some(ScalarStyle::SingleQuoted)) => {
            if s.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
                return Err("single-quoted string cannot preserve a control or line break".into());
            }
            Ok(format!("'{}'", s.replace('\'', "''")))
        }
        (Value::String(s), Some(ScalarStyle::DoubleQuoted)) => {
            use std::fmt::Write as _;
            let mut token = String::from("\"");
            for c in s.chars() {
                match c {
                    '\0' => return Err("embedded NUL cannot be saved".into()),
                    '\\' => token.push_str("\\\\"),
                    '"' => token.push_str("\\\""),
                    '\n' => token.push_str("\\n"),
                    '\r' => token.push_str("\\r"),
                    '\t' => token.push_str("\\t"),
                    c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => {
                        write!(token, "\\u{:04x}", c as u32)?;
                    }
                    c => token.push(c),
                }
            }
            token.push('"');
            Ok(token)
        }
        _ => Err("unsupported changed source form; save supports existing canonical scalars only".into()),
    }
}

pub(super) fn save_candidate(source: &str, target: &str, changes: &[Parameter]) -> Result<String> {
    let before_origins = origins(source)?;
    let locations = before_origins.get(target).ok_or("target node not found in YAML")?;
    let scratch = Scratch::new()?;
    let before = scratch.0.join("before.yaml");
    let after = scratch.0.join("after.yaml");
    fs::write(&before, source)?;
    let mut expected = typed(&before, &before_origins)?;
    let target_values = expected.get_mut(target).ok_or("missing target map")?;
    let mut edits = Vec::new();
    for change in changes {
        let old = target_values.get(&change.name).ok_or("missing original ROS value")?;
        let new = match change.value.type_ {
            1 => Value::Bool(change.value.bool_value),
            2 => Value::Int(change.value.integer_value),
            3 => Value::Double(change.value.double_value.to_bits()),
            4 => Value::String(change.value.string_value.clone()),
            _ => return Err("changed arrays and other nonscalar parameters are not supported by save".into()),
        };
        if old.scalar_type().is_none() || old.scalar_type() != new.scalar_type() || old == &new {
            return Err("invalid save edit type or unchanged value".into());
        }
        let location = locations.get(&change.name).ok_or("missing source origin")?;
        let token = save_token(&new, location)?;
        edits.push((location, token));
        target_values.insert(change.name.clone(), new);
    }
    edits.sort_unstable_by_key(|(location, _)| std::cmp::Reverse(location.span.start));
    let mut candidate = source.to_owned();
    for (location, token) in edits {
        candidate = replace(&candidate, location, &token)?;
    }
    let after_origins = origins(&candidate)?;
    fs::write(&after, &candidate)?;
    if typed(&after, &after_origins)? != expected {
        return Err("candidate ROS typed map differs from intended values; file not saved".into());
    }
    Ok(candidate)
}

pub(super) fn run(
    path: &Path,
    node: &str,
    parameter: &str,
    token: &str,
    mut out: impl Write,
) -> Result<()> {
    let source = read_source(path)?;
    let before_origins = origins(&source)?;
    let location = before_origins
        .get(node)
        .and_then(|names| names.get(parameter))
        .ok_or("target parameter not found")?;
    let candidate = replace(&source, location, token)?;
    let after_origins = origins(&candidate)?;
    let scratch = Scratch::new()?;
    let before = scratch.0.join("before.yaml");
    let after = scratch.0.join("after.yaml");
    fs::write(&before, &source)?;
    fs::write(&after, &candidate)?;
    let mut before_values = typed(&before, &before_origins)?;
    let mut after_values = typed(&after, &after_origins)?;
    let old = before_values
        .get_mut(node)
        .and_then(|values| values.remove(parameter))
        .ok_or("missing original ROS value")?;
    let new = after_values
        .get_mut(node)
        .and_then(|values| values.remove(parameter))
        .ok_or("missing candidate ROS value")?;
    let kind = old
        .scalar_type()
        .ok_or("original parameter is not a scalar")?;
    if new.scalar_type() != Some(kind) {
        return Err("replacement changes ROS parameter type".into());
    }
    if old == new {
        return Err("replacement does not change the ROS value".into());
    }
    if before_values != after_values {
        return Err("unrelated ROS parameter values changed".into());
    }

    // A human-readable, one-line diff; not an applyable patch.
    let start = source[..location.span.start]
        .rfind('\n')
        .map_or(0, |p| p + 1);
    let end = source[location.span.end..]
        .find('\n')
        .map_or(source.len(), |p| location.span.end + p);
    let line_no = source[..start].bytes().filter(|b| *b == b'\n').count() + 1;
    let old_line = source[start..end].trim_end_matches('\r');
    let new_line = format!(
        "{}{}{}",
        &source[start..location.span.start],
        token,
        &source[location.span.end..end]
    );
    writeln!(
        out,
        "{node} {parameter} ({kind})\n@@ line {line_no} @@\n-{old_line}\n+{}",
        new_line.trim_end_matches('\r')
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_origin_and_byte_local_replacement() {
        let source = "# keep\r\n/n:\r\n  ros__parameters:\r\n    nested:\r\n      kp: 1.0 # comment\r\n    other: 1.0";
        let map = origins(source).unwrap();
        let candidate = replace(source, &map["/n"]["nested.kp"], "2.0").unwrap();
        assert_eq!(candidate, source.replace("kp: 1.0", "kp: 2.0"));
        assert!(replace(source, &map["/n"]["nested.kp"], "2.0 # inject").is_err());
    }

    #[test]
    fn ambiguous_and_unsupported_documents_are_rejected() {
        for source in [
            "/n:\n  ros__parameters:\n    a: 1\n    a: 2\n",
            "/n:\n  ros__parameters:\n    a: {b: 1}\n    a.b: 2\n",
            "/**:\n  ros__parameters:\n    a: 1\n",
            "/n:\n  ros__parameters:\n    a: &anchor 1\n",
            "/n:\n  ros__parameters:\n    a: !!int 1\n",
        ] {
            assert!(origins(source).is_err(), "{source}");
        }
    }
}
