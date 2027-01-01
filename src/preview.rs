use crate::{
    Result,
    files::{MAX_BYTES, read_source},
    native::{self, Value},
    selector, valid_fqn,
};
use oneyaml::{Document, NodeKind, NodeRef, ScalarStyle};
use ros_env::rcl_interfaces::msg::{Parameter, ParameterValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder},
    io::Write,
    ops::Range,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_DEPTH: usize = 32;

struct ScalarLocation {
    span: Range<usize>,
    style: ScalarStyle,
}

enum Location {
    Scalar(ScalarLocation),
    Array {
        span: Range<usize>,
        members: Vec<ScalarLocation>,
    },
}

fn scalar_location(node: NodeRef<'_>) -> Result<ScalarLocation> {
    guard(node)?;
    let scalar = node.as_scalar().ok_or("expected a scalar parameter")?;
    let span = node.span();
    Ok(ScalarLocation {
        span: span.start..span.end,
        style: scalar.style(),
    })
}
type Origins = BTreeMap<String, BTreeMap<String, Location>>;
type EffectiveOrigins = BTreeMap<String, String>;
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
        let location = match value.kind() {
            NodeKind::Scalar => Location::Scalar(scalar_location(value)?),
            NodeKind::Sequence => {
                let sequence = value.as_sequence().ok_or("invalid sequence")?;
                if sequence.is_empty() {
                    return Err("empty array outside preview subset".into());
                }
                let mut members = Vec::new();
                for member in sequence.iter() {
                    let location = scalar_location(member)?;
                    let span = value.span();
                    if location.span.start < span.start
                        || location.span.end > span.end
                        || location.span.start >= location.span.end
                        || members.last().is_some_and(|previous: &ScalarLocation| {
                            previous.span.end > location.span.start
                        })
                    {
                        return Err("invalid array member origin".into());
                    }
                    members.push(location);
                }
                let span = value.span();
                Location::Array {
                    span: span.start..span.end,
                    members,
                }
            }
            _ => return Err("unsupported parameter source".into()),
        };
        if out.insert(name, location).is_some() {
            return Err("ambiguous flattened parameter origin".into());
        }
    }
    Ok(())
}

fn origins(source: &str) -> Result<Origins> {
    selector_origins(source, false)
}

fn selector_origins(source: &str, allow_patterns: bool) -> Result<Origins> {
    Ok(ordered_selector_origins(source, allow_patterns)?.0)
}

fn ordered_selector_origins(source: &str, allow_patterns: bool) -> Result<(Origins, Vec<String>)> {
    if source.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with('%') || line.starts_with("---") || line.starts_with("...")
    }) {
        return Err("YAML directives and document markers are outside the preview subset".into());
    }
    let doc = Document::parse(source)?;
    let mut result = BTreeMap::new();
    let mut order = Vec::new();
    for (node, value) in mapping(doc.root().ok_or("missing YAML document")?)? {
        if allow_patterns {
            if !selector::valid_selector(&node) {
                return Err("unsupported ROS node selector".into());
            }
        } else if !valid_fqn(&node) {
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
        order.push(node.clone());
        result.insert(node, names);
    }
    if result.is_empty() {
        return Err("empty parameter document".into());
    }
    Ok((result, order))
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

fn validate_replacement(source: &str, location: &ScalarLocation, token: &str) -> Result<()> {
    let style = location.style;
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
    let old_doc = Document::parse(old)?;
    let old_root = old_doc.root().ok_or("missing original scalar")?;
    guard(old_root)?;
    if old_root.span().start != 0
        || old_root.span().end != old.len()
        || old_root
            .as_scalar()
            .is_none_or(|scalar| scalar.style() != style)
    {
        return Err("invalid original scalar span".into());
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
    Ok(())
}

// Build the candidate once, in source order. Repeated full-file clones for
// arrays with many changed elements would be quadratic.
fn replace_many(source: &str, mut edits: Vec<(Range<usize>, String)>) -> Result<String> {
    edits.sort_unstable_by_key(|(span, _)| span.start);
    let mut candidate = String::with_capacity(source.len());
    let mut cursor = 0;
    for (span, token) in edits {
        let unchanged = source
            .get(cursor..span.start)
            .ok_or("overlapping or invalid save edits; file not saved")?;
        if candidate
            .len()
            .saturating_add(unchanged.len())
            .saturating_add(token.len())
            > MAX_BYTES
        {
            return Err("candidate too large".into());
        }
        candidate.push_str(unchanged);
        candidate.push_str(&token);
        cursor = span.end;
    }
    let tail = source.get(cursor..).ok_or("invalid source span")?;
    if candidate.len().saturating_add(tail.len()) > MAX_BYTES {
        return Err("candidate too large".into());
    }
    candidate.push_str(tail);
    Ok(candidate)
}

fn replace(source: &str, location: &ScalarLocation, token: &str) -> Result<String> {
    validate_replacement(source, location, token)?;
    replace_many(source, vec![(location.span.clone(), token.to_owned())])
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

// List exact selectors from the bounded source using the same origin rules
// as comparison. Typed ROS validation still occurs before reading a target.
pub(super) fn node_selection(path: &Path) -> Result<(Vec<String>, bool)> {
    let origins = selector_origins(&read_source(path)?, true)?;
    let effective = origins.keys().any(|node| !valid_fqn(node));
    let nodes = origins.into_keys().filter(|node| valid_fqn(node)).collect();
    Ok((nodes, effective))
}

// Classify and read the same immutable source so the UI's write mode
// cannot disagree with the values fetched from that snapshot.
pub(super) fn read_tui_file(
    path: &Path,
    node: &str,
) -> Result<(BTreeMap<String, Value>, bool, EffectiveOrigins)> {
    read_tui_text(&read_source(path)?, node)
}

pub(super) fn read_tui_text(
    source: &str,
    node: &str,
) -> Result<(BTreeMap<String, Value>, bool, EffectiveOrigins)> {
    let effective = selector_origins(source, true)?
        .keys()
        .any(|key| !valid_fqn(key));
    let (values, origins) = if effective {
        read_effective_text_impl(source, node, true)?
    } else {
        (read_text(source, node)?, BTreeMap::new())
    };
    Ok((values, effective, origins))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SourcePosition {
    pub(super) line: usize,
    pub(super) byte_column: usize,
    pub(super) utf16_column: usize,
    // Editors using display columns may disagree on tabs or wide characters.
    // Only specify their column if the prefix is unambiguously single-width.
    pub(super) plain_column: Option<usize>,
}

fn parameter_position(source: &str, node: &str, parameter: &str) -> Result<SourcePosition> {
    let origins = selector_origins(source, true)?;
    let selector = if origins.keys().any(|key| !valid_fqn(key)) {
        // Re-resolve the current source with the native rclcpp API. The
        // selector displayed in a previous TUI snapshot is not authoritative.
        let (_, winners) = read_effective_text_impl(source, node, true)?;
        winners
            .get(parameter)
            .ok_or("effective parameter origin unavailable")?
            .clone()
    } else {
        node.to_owned()
    };
    let location = origins
        .get(&selector)
        .and_then(|names| names.get(parameter))
        .ok_or("target parameter not found in YAML")?;
    let start = match location {
        Location::Scalar(location) => location.span.start,
        Location::Array { members, .. } => members.first().ok_or("empty array origin")?.span.start,
    };
    let preceding = source.get(..start).ok_or("invalid value origin")?;
    let prefix = preceding.rsplit('\n').next().unwrap_or("");
    let byte_column = prefix.len() + 1;
    let plain = prefix.bytes().all(|b| b == b' ' || b.is_ascii_graphic());
    Ok(SourcePosition {
        line: preceding.bytes().filter(|&b| b == b'\n').count() + 1,
        byte_column,
        utf16_column: prefix.encode_utf16().count() + 1,
        plain_column: plain.then_some(byte_column),
    })
}

// Re-read the source at editor launch rather than using a stale comparison.
pub(super) fn source_position(path: &Path, node: &str, parameter: &str) -> Result<SourcePosition> {
    parameter_position(&read_source(path)?, node, parameter)
}

pub(super) fn read_text(source: &str, node: &str) -> Result<BTreeMap<String, Value>> {
    let origins = origins(source)?;
    if !origins.contains_key(node) {
        return Err("target node not found in YAML".into());
    }
    let scratch = Scratch::new()?;
    let snapshot = scratch.0.join("before.yaml");
    fs::write(&snapshot, source)?;
    typed(&snapshot, &origins)?
        .remove(node)
        .ok_or_else(|| "target node not found".into())
}

// Read-only comparison for an explicitly selected concrete node. Validate the
// source subset independently, then delegate effective parameters to rclcpp.
// CLI Apply, Save, and Preview retain the exact-selector subset. TUI Apply
// uses the typed immutable read_tui_text snapshot and verified origins instead.
pub(super) fn read_effective_file(path: &Path, node: &str) -> Result<BTreeMap<String, Value>> {
    read_effective_text(&read_source(path)?, node)
}

fn read_effective_text(source: &str, node: &str) -> Result<BTreeMap<String, Value>> {
    Ok(read_effective_text_impl(source, node, false)?.0)
}

fn read_effective_text_impl(
    source: &str,
    node: &str,
    with_origins: bool,
) -> Result<(BTreeMap<String, Value>, EffectiveOrigins)> {
    if !valid_fqn(node) {
        return Err("comparison target must be an exact fully qualified node name".into());
    }
    let (origins, order) = ordered_selector_origins(source, true)?;
    let scratch = Scratch::new()?;
    let snapshot = scratch.0.join("before.yaml");
    fs::write(&snapshot, source)?;
    let mut source_values = BTreeMap::new();
    for (pattern, names) in &origins {
        let values = native::read_selector(&snapshot, pattern)?;
        if !names.keys().eq(values.keys()) {
            return Err("source and ROS parameter names disagree".into());
        }
        if with_origins {
            source_values.insert(pattern.clone(), values);
        }
    }
    let (effective, native_origins) = if with_origins {
        native::read_effective_with_origins(&snapshot, node)?
    } else {
        (native::read_effective(&snapshot, node)?, None)
    };
    if effective
        .keys()
        .any(|name| !origins.values().any(|names| names.contains_key(name)))
    {
        return Err("source and ROS parameter names disagree".into());
    }
    let verified = verified_origins(&effective, &order, &source_values, native_origins);
    Ok((effective, verified))
}

// Native selector slices must agree with the full native resolver before
// returning a provenance record. Here we independently verify source order,
// unique AST names and the winning selector's exact typed value (including
// signed zero). A discrepancy makes every attribution unknown.
fn verified_origins(
    effective: &BTreeMap<String, Value>,
    order: &[String],
    source_values: &Values,
    provenance: Option<native::Provenance>,
) -> EffectiveOrigins {
    let Some(provenance) = provenance else {
        return BTreeMap::new();
    };
    if provenance.selectors.as_slice() != order
        || !effective.keys().eq(provenance.origins.keys())
        || provenance.origins.iter().any(|(name, selector)| {
            source_values
                .get(selector)
                .and_then(|values| values.get(name))
                != effective.get(name)
        })
    {
        return BTreeMap::new();
    }
    provenance.origins
}

// Render only supported ROS scalars; the native parser must reproduce every
// exact typed value before any candidate can be committed.
fn save_token(value: &Value, style: ScalarStyle) -> Result<String> {
    match (value, style) {
        (Value::Bool(v), ScalarStyle::Plain) => Ok(v.to_string()),
        (Value::Int(v), ScalarStyle::Plain) => Ok(v.to_string()),
        (Value::Double(bits), ScalarStyle::Plain) => {
            let value = f64::from_bits(*bits);
            if !value.is_finite() {
                return Err("non-finite double cannot be saved".into());
            }
            // Display emits the round-trip decimal without exponent notation.
            let mut token = value.to_string();
            if !token.contains('.') {
                token.push_str(".0");
            }
            Ok(token)
        }
        (Value::String(s), ScalarStyle::SingleQuoted) => {
            if s.chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                return Err("single-quoted string cannot preserve a control or line break".into());
            }
            Ok(format!("'{}'", s.replace('\'', "''")))
        }
        (Value::String(s), ScalarStyle::DoubleQuoted) => {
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
        _ => Err("unsupported changed source form; save requires canonical scalar tokens".into()),
    }
}

fn save_value(value: &ParameterValue) -> Result<Value> {
    Ok(match value.type_ {
        1 => Value::Bool(value.bool_value),
        2 => Value::Int(value.integer_value),
        3 => Value::Double(value.double_value.to_bits()),
        4 => Value::String(value.string_value.clone()),
        6 => Value::Array(
            6,
            value
                .bool_array_value
                .iter()
                .copied()
                .map(Value::Bool)
                .collect(),
        ),
        7 => Value::Array(
            7,
            value
                .integer_array_value
                .iter()
                .copied()
                .map(Value::Int)
                .collect(),
        ),
        8 => Value::Array(
            8,
            value
                .double_array_value
                .iter()
                .map(|v| Value::Double(v.to_bits()))
                .collect(),
        ),
        9 => Value::Array(
            9,
            value
                .string_array_value
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
        _ => return Err("unsupported save parameter type".into()),
    })
}

// Resize only a simple sequence whose inter-element trivia is entirely
// delimiters and whitespace. Never guess the ownership of an item comment.
fn resize_simple_array(
    source: &str,
    span: &Range<usize>,
    members: &[ScalarLocation],
    old: &[Value],
    new: &[Value],
) -> Result<(Range<usize>, String)> {
    let first = members.first().ok_or("empty array cannot be resized")?;
    let last = members.last().ok_or("empty array cannot be resized")?;
    let prefix = source
        .get(span.start..first.span.start)
        .ok_or("invalid array span")?;
    let suffix = source
        .get(last.span.end..span.end)
        .ok_or("invalid array span")?;
    let flow = prefix.trim() == "[";
    let unsupported =
        "array length change requires a simple sequence without item comments; file not saved";
    let default_separator;
    if flow {
        if !matches!(suffix.trim(), "]" | ",]")
            && !suffix
                .trim()
                .strip_prefix(',')
                .is_some_and(|s| s.trim() == "]")
        {
            return Err(unsupported.into());
        }
        default_separator = ", ".to_owned();
    } else {
        // First item must start on an ordinary indented block-sequence line.
        let line_start = source[..first.span.start].rfind('\n').map_or(0, |i| i + 1);
        let leading = &source[line_start..first.span.start];
        let (indent, marker) = leading.split_once('-').ok_or(unsupported)?;
        if !indent.bytes().all(|b| b == b' ')
            || marker.is_empty()
            || !marker.bytes().all(|b| b == b' ')
        {
            return Err(unsupported.into());
        }
        let last_line_tail = source[last.span.end..].split('\n').next().unwrap_or("");
        if !last_line_tail.trim().is_empty() || !suffix.trim().is_empty() {
            return Err(unsupported.into());
        }
        let newline = if line_start >= 2 && source.as_bytes()[line_start - 2] == b'\r' {
            "\r\n"
        } else {
            "\n"
        };
        default_separator = format!("{newline}{indent}-{marker}");
    }
    let mut separator = None;
    for pair in members.windows(2) {
        let gap = source
            .get(pair[0].span.end..pair[1].span.start)
            .ok_or("invalid array span")?;
        if flow {
            if gap.trim() != "," {
                return Err(unsupported.into());
            }
        } else if gap != default_separator {
            return Err(unsupported.into());
        }
        // Retain a common separator; mixed wrapping is conservatively rejected.
        if separator.is_some_and(|previous| previous != gap) {
            return Err(unsupported.into());
        }
        separator = Some(gap);
    }
    for member in members {
        let token = source
            .get(member.span.clone())
            .ok_or("invalid array member span")?;
        if token.contains(['\r', '\n']) {
            return Err(unsupported.into());
        }
    }
    let separator = separator.unwrap_or(&default_separator);
    let replacement = render_array_members(source, members, old, new, separator, 0)?;
    Ok((first.span.start..last.span.end, replacement))
}

fn render_array_members(
    source: &str,
    members: &[ScalarLocation],
    old: &[Value],
    new: &[Value],
    separator: &str,
    start: usize,
) -> Result<String> {
    let mut replacement = String::new();
    for (index, value) in new.iter().enumerate().skip(start) {
        if index != start {
            replacement.push_str(separator);
        }
        let original = members.get(index).and_then(|m| source.get(m.span.clone()));
        if old.get(index) == Some(value) && original.is_some_and(|s| !s.contains(['\r', '\n'])) {
            replacement.push_str(original.ok_or("missing array member")?);
        } else {
            let style = match value {
                Value::String(_) => match members.get(index).map(|m| m.style) {
                    Some(ScalarStyle::SingleQuoted) => ScalarStyle::SingleQuoted,
                    _ => ScalarStyle::DoubleQuoted,
                },
                _ => ScalarStyle::Plain,
            };
            // Canonical double quotes also represent control characters and line breaks.
            let token = save_token(value, style).or_else(|error| {
                if matches!(value, Value::String(_)) && style == ScalarStyle::SingleQuoted {
                    save_token(value, ScalarStyle::DoubleQuoted)
                } else {
                    Err(error)
                }
            })?;
            replacement.push_str(&token);
        }
        if replacement.len() > MAX_BYTES {
            return Err("candidate too large".into());
        }
    }
    Ok(replacement)
}

// Keep the byte-local fast path, and otherwise render only the target
// sequence. Item comments may be removed when there is no safe correspondence.
// Appending an unchanged prefix can preserve even item comments.
fn resize_array(
    source: &str,
    span: &Range<usize>,
    members: &[ScalarLocation],
    old: &[Value],
    new: &[Value],
) -> Result<(Range<usize>, String)> {
    if let Ok(edit) = resize_simple_array(source, span, members, old, new) {
        return Ok(edit);
    }
    let first = members.first().ok_or("missing array member")?;
    let last = members.last().ok_or("missing array member")?;
    let sequence = source.get(span.clone()).ok_or("invalid array span")?;
    let append = new.len() > old.len() && new.starts_with(old);
    if sequence.starts_with('[') && sequence.ends_with(']') {
        let suffix = source
            .get(last.span.end..span.end - 1)
            .ok_or("invalid array end")?;
        if append && matches!(suffix.trim(), "" | ",") {
            let appended = render_array_members(source, members, old, new, ", ", old.len())?;
            return Ok((last.span.end..last.span.end, format!(", {appended}")));
        }
        let body = render_array_members(source, members, old, new, ", ", 0)?;
        return Ok((span.start + 1..span.end - 1, body));
    }

    // A block sequence starts with an ordinary indented dash. Preserve the
    // first dash, and end strictly before the last item's line terminator.
    let line_start = source[..first.span.start].rfind('\n').map_or(0, |i| i + 1);
    let leading = &source[line_start..first.span.start];
    let (indent, marker) = leading
        .split_once('-')
        .ok_or("unsupported block sequence")?;
    if !indent.bytes().all(|b| b == b' ') || marker.is_empty() || !marker.bytes().all(|b| b == b' ')
    {
        return Err("unsupported block sequence".into());
    }
    let newline = if line_start >= 2 && source.as_bytes()[line_start - 2] == b'\r' {
        "\r\n"
    } else {
        "\n"
    };
    let separator = format!("{newline}{indent}-{marker}");
    let tail = source[last.span.end..].split('\n').next().unwrap_or("");
    let tail = tail.strip_suffix('\r').unwrap_or(tail);
    if !(tail.trim().is_empty() || tail.trim_start().starts_with('#')) {
        return Err("unsupported block sequence end".into());
    }
    let line_end = last.span.end + tail.len();
    if append {
        let appended = render_array_members(source, members, old, new, &separator, old.len())?;
        return Ok((line_end..line_end, format!("{separator}{appended}")));
    }
    let body = render_array_members(source, members, old, new, &separator, 0)?;
    Ok((first.span.start..line_end, body))
}

fn collect_edits(
    source: &str,
    location: &Location,
    old: &Value,
    new: &Value,
    edits: &mut Vec<(Range<usize>, String)>,
) -> Result<()> {
    if old == new {
        return Err("invalid save edit: unchanged value".into());
    }
    match (location, old, new) {
        (Location::Scalar(location), old, new)
            if old.scalar_type().is_some() && old.scalar_type() == new.scalar_type() =>
        {
            let token = save_token(new, location.style)?;
            validate_replacement(source, location, &token)?;
            edits.push((location.span.clone(), token));
        }
        (
            Location::Array { span, members },
            Value::Array(old_kind, old),
            Value::Array(new_kind, new),
        ) if old_kind == new_kind && matches!(*old_kind, 6..=9) => {
            if old.is_empty() || new.is_empty() || old.len() != members.len() {
                return Err("empty array or invalid array origin; file not saved".into());
            }
            let expected = old[0].scalar_type();
            if expected.is_none() || old.iter().chain(new).any(|v| v.scalar_type() != expected) {
                return Err("invalid array element type".into());
            }
            if old.len() != new.len() {
                edits.push(resize_array(source, span, members, old, new)?);
            } else {
                for ((location, old), new) in members.iter().zip(old).zip(new) {
                    if old != new {
                        let token = save_token(new, location.style)?;
                        validate_replacement(source, location, &token)?;
                        edits.push((location.span.clone(), token));
                    }
                }
            }
        }
        _ => return Err("invalid save edit type or source form".into()),
    }
    Ok(())
}

fn typed_selectors(path: &Path, origins: &Origins) -> Result<Values> {
    origins
        .iter()
        .map(|(selector, names)| {
            let values = native::read_selector(path, selector)?;
            if !names.keys().eq(values.keys()) {
                return Err("source and ROS parameter names disagree".into());
            }
            Ok((selector.clone(), values))
        })
        .collect()
}

// Native matching and ordered provenance are authoritative; reconstruct
// only the parameter overlay from the native matched selector list.
fn audited_effective(
    path: &Path,
    node: &str,
    order: &[String],
    source_values: &Values,
) -> Result<(BTreeMap<String, Value>, EffectiveOrigins, Vec<String>)> {
    if !valid_fqn(node) {
        return Err("invalid concrete graph node; file not saved".into());
    }
    let (effective, provenance) = native::read_effective_provenance(path, node, true)?;
    let provenance = provenance.ok_or("native source attribution unavailable; file not saved")?;
    if provenance.selectors.as_slice() != order {
        return Err("native selector order differs; file not saved".into());
    }
    let matched = provenance.matched_selectors.clone();
    if !order
        .iter()
        .filter(|key| matched.contains(key))
        .eq(matched.iter())
    {
        return Err("native matched selector order differs; file not saved".into());
    }
    let mut overlay = BTreeMap::new();
    for selector in &matched {
        for name in source_values
            .get(selector)
            .ok_or("unknown matched selector")?
            .keys()
        {
            overlay.insert(name.clone(), selector.clone());
        }
    }
    let verified = verified_origins(&effective, order, source_values, Some(provenance));
    if !effective.keys().eq(verified.keys()) || verified != overlay {
        return Err("native source attribution is unknown; file not saved".into());
    }
    Ok((effective, verified, matched))
}

pub(super) struct SharedCandidate {
    pub(super) text: String,
    pub(super) impacts: Vec<DefinitionImpact>,
}

// Group parameters only when they have the same winning selector and exactly
// the same visible-node impact. Later overrides can differ per parameter.
pub(super) struct DefinitionImpact {
    pub(super) selector: String,
    pub(super) parameters: Vec<String>,
    pub(super) affected: Vec<String>,
    pub(super) overridden: Vec<String>,
    pub(super) unmatched: usize,
}

pub(super) fn save_shared_candidate(
    source: &str,
    target: &str,
    shared: &str,
    change: &Parameter,
    nodes: &[String],
) -> Result<SharedCandidate> {
    if !selector::valid_selector(shared) || valid_fqn(shared) {
        return Err("shared Save requires a wildcard selector".into());
    }
    save_reviewed_candidate(
        source,
        target,
        std::slice::from_ref(change),
        &BTreeMap::from([(change.name.clone(), shared.to_owned())]),
        nodes,
    )
}

// Edit existing winning exact/shared values in one byte-preserving candidate.
// Audit native resolution before and after for each observed concrete node,
// regardless of the number of parameters or selectors in the batch.
pub(super) fn save_reviewed_candidate(
    source: &str,
    target: &str,
    changes: &[Parameter],
    reviewed_winners: &EffectiveOrigins,
    nodes: &[String],
) -> Result<SharedCandidate> {
    if !valid_fqn(target) || changes.is_empty() {
        return Err("shared Save requires a concrete node and changed parameters".into());
    }
    if nodes.len() > 128 {
        return Err("graph exceeds 128 visible nodes; file not saved".into());
    }
    if !nodes.windows(2).all(|pair| pair[0] < pair[1]) {
        return Err("visible graph has duplicate or unordered node names; file not saved".into());
    }
    if !nodes.iter().any(|node| node == target) {
        return Err("selected node is not visible in graph; file not saved".into());
    }
    let (before_origins, order) = ordered_selector_origins(source, true)?;
    let scratch = Scratch::new()?;
    let before = scratch.0.join("before.yaml");
    let after = scratch.0.join("after.yaml");
    fs::write(&before, source)?;
    let source_values = typed_selectors(&before, &before_origins)?;
    let (effective, winners, _) = audited_effective(&before, target, &order, &source_values)?;
    let mut expected = source_values.clone();
    let mut edits = Vec::new();
    let mut updates = BTreeMap::new();
    for change in changes {
        let name = &change.name;
        if updates.contains_key(name) || !parameter_key(name) {
            return Err("duplicate or unsupported save parameter; file not saved".into());
        }
        let origin = reviewed_winners
            .get(name)
            .filter(|origin| winners.get(name) == Some(*origin))
            .ok_or("selected parameter no longer has the reviewed origin; file not saved")?;
        let old = effective.get(name).ok_or("missing effective value")?;
        let new = save_value(&change.value)?;
        let location = before_origins
            .get(origin)
            .and_then(|names| names.get(name))
            .ok_or("missing reviewed parameter origin")?;
        collect_edits(source, location, old, &new, &mut edits)?;
        expected
            .get_mut(origin)
            .ok_or("missing reviewed selector")?
            .insert(name.clone(), new.clone());
        updates.insert(
            name.clone(),
            (origin.clone(), new, Vec::new(), Vec::new(), 0_usize),
        );
    }
    let candidate = replace_many(source, edits)?;
    let (after_origins, after_order) = ordered_selector_origins(&candidate, true)?;
    fs::write(&after, &candidate)?;
    if after_order != order || typed_selectors(&after, &after_origins)? != expected {
        return Err("candidate selector map differs from intended values; file not saved".into());
    }

    for node in nodes {
        let (mut old_effective, old_winners, old_matched) =
            audited_effective(&before, node, &order, &source_values)?;
        let (new_effective, new_winners, new_matched) =
            audited_effective(&after, node, &order, &expected)?;
        if old_winners != new_winners || old_matched != new_matched {
            return Err("candidate changed native selector resolution; file not saved".into());
        }
        for (name, (origin, value, affected, overridden, unmatched)) in &mut updates {
            if old_winners
                .get(name)
                .is_some_and(|winner| winner.as_str() == origin.as_str())
            {
                old_effective.insert(name.clone(), value.clone());
                affected.push(node.clone());
            } else if old_matched.contains(origin) {
                overridden.push(node.clone());
            } else {
                *unmatched += 1;
            }
        }
        if old_effective != new_effective {
            return Err("candidate changed unrelated effective values; file not saved".into());
        }
    }

    let mut groups = BTreeMap::<_, Vec<String>>::new();
    for (name, (origin, _, affected, overridden, unmatched)) in updates {
        if !affected.iter().any(|node| node == target) {
            return Err("selected concrete node not affected; file not saved".into());
        }
        groups
            .entry((origin, affected, overridden, unmatched))
            .or_default()
            .push(name);
    }
    let impacts = groups
        .into_iter()
        .map(
            |((selector, affected, overridden, unmatched), parameters)| DefinitionImpact {
                selector,
                parameters,
                affected,
                overridden,
                unmatched,
            },
        )
        .collect();
    Ok(SharedCandidate {
        text: candidate,
        impacts,
    })
}

// Save only existing, winning exact values. Never add a selector or parameter,
// change declaration order, or edit a shared declaration implicitly.
pub(super) fn save_effective_candidate(
    source: &str,
    target: &str,
    changes: &[Parameter],
) -> Result<String> {
    if !valid_fqn(target) {
        return Err("Save requires a concrete fully qualified node name".into());
    }
    let (before_origins, expected_order) = ordered_selector_origins(source, true)?;
    if !before_origins.keys().any(|key| !valid_fqn(key)) {
        return Err("expected a wildcard source".into());
    }
    let (mut expected_effective, winners) = read_effective_text_impl(source, target, true)?;
    if !expected_effective.keys().eq(winners.keys()) {
        return Err("Effective YAML source attribution is unknown; file not saved".into());
    }
    if changes.is_empty() {
        return Ok(source.to_owned());
    }
    let scratch = Scratch::new()?;
    let before = scratch.0.join("before.yaml");
    let after = scratch.0.join("after.yaml");
    fs::write(&before, source)?;
    let mut expected = typed_selectors(&before, &before_origins)?;
    let mut edits = Vec::new();
    let mut seen = BTreeSet::new();

    for change in changes {
        let name = &change.name;
        if !seen.insert(name) || !parameter_key(name) {
            return Err("duplicate or unsupported save parameter; file not saved".into());
        }
        let old = expected_effective
            .get(name)
            .ok_or("missing effective value")?;
        let new = save_value(&change.value)?;
        let same_type = match (old, &new) {
            (Value::Array(old_kind, _), Value::Array(new_kind, _)) => old_kind == new_kind,
            _ => old.scalar_type().is_some() && old.scalar_type() == new.scalar_type(),
        };
        if old == &new || !same_type {
            return Err("invalid save edit type or unchanged value".into());
        }
        if winners.get(name).is_none_or(|winner| winner != target) {
            return Err(format!(
                "parameter {name:?} is defined by a shared selector; ordinary Save never adds an exact override or changes a shared definition; file not saved"
            )
            .into());
        }
        let location = before_origins
            .get(target)
            .and_then(|locations| locations.get(name))
            .ok_or("missing exact source origin")?;
        collect_edits(source, location, old, &new, &mut edits)?;
        expected
            .get_mut(target)
            .ok_or("missing exact selector")?
            .insert(name.clone(), new.clone());
        expected_effective.insert(name.clone(), new);
    }

    let candidate = replace_many(source, edits)?;
    let (after_origins, after_order) = ordered_selector_origins(&candidate, true)?;
    fs::write(&after, &candidate)?;
    // The entire ordered, typed selector map is preserved except for the
    // named concrete target. This protects even future/non-running nodes.
    if after_order != expected_order || typed_selectors(&after, &after_origins)? != expected {
        return Err("candidate selector map differs from intended values; file not saved".into());
    }
    let (effective, after_winners) = read_effective_text_impl(&candidate, target, true)?;
    if effective != expected_effective
        || !effective.keys().eq(after_winners.keys())
        || changes.iter().any(|change| {
            after_winners
                .get(&change.name)
                .is_none_or(|winner| winner != target)
        })
    {
        return Err(
            "candidate effective values differ from intended values; file not saved".into(),
        );
    }
    Ok(candidate)
}

pub(super) fn save_candidate(source: &str, target: &str, changes: &[Parameter]) -> Result<String> {
    let before_origins = origins(source)?;
    let locations = before_origins
        .get(target)
        .ok_or("target node not found in YAML")?;
    let scratch = Scratch::new()?;
    let before = scratch.0.join("before.yaml");
    let after = scratch.0.join("after.yaml");
    fs::write(&before, source)?;
    let mut expected = typed(&before, &before_origins)?;
    let target_values = expected.get_mut(target).ok_or("missing target map")?;
    let mut edits = Vec::new();
    for change in changes {
        let old = target_values
            .get(&change.name)
            .ok_or("missing original ROS value")?;
        let new = save_value(&change.value)?;
        let location = locations.get(&change.name).ok_or("missing source origin")?;
        collect_edits(source, location, old, &new, &mut edits)?;
        target_values.insert(change.name.clone(), new);
    }
    let candidate = replace_many(source, edits)?;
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
    let Location::Scalar(location) = location else {
        return Err("preview supports existing scalar values only".into());
    };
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

    fn double_change(name: &str, value: f64) -> Parameter {
        Parameter {
            name: name.into(),
            value: ParameterValue {
                type_: 3,
                double_value: value,
                ..Default::default()
            },
        }
    }

    #[test]
    fn shared_save_distinguishes_real_winners_overrides_and_nonmatches() {
        let source = concat!(
            "/robot/*:\n  ros__parameters:\n    gain: 1.0 # shared\n    other: 7\n",
            "/robot/sibling:\n  ros__parameters:\n    gain: 9.0\n",
            "/other/node:\n  ros__parameters:\n    other: 4\n",
        );
        let nodes = [
            "/no_match/node".into(),
            "/other/node".into(),
            "/robot/controller".into(),
            "/robot/future".into(),
            "/robot/sibling".into(),
        ];
        let plan = save_shared_candidate(
            source,
            "/robot/controller",
            "/robot/*",
            &double_change("gain", 2.0),
            &nodes,
        )
        .unwrap();
        assert_eq!(plan.text, source.replace("gain: 1.0", "gain: 2.0"));
        assert_eq!(
            plan.impacts[0].affected,
            ["/robot/controller", "/robot/future"]
        );
        assert_eq!(plan.impacts[0].overridden, ["/robot/sibling"]);
        assert_eq!(plan.impacts[0].unmatched, 2);
        assert!(
            save_shared_candidate(
                source,
                "/robot/sibling",
                "/robot/*",
                &double_change("gain", 2.0),
                &nodes,
            )
            .is_err()
        );
        let mut duplicate = nodes.to_vec();
        duplicate.push("/robot/sibling".into());
        assert!(
            save_shared_candidate(
                source,
                "/robot/controller",
                "/robot/*",
                &double_change("gain", 2.0),
                &duplicate,
            )
            .is_err()
        );
        let scratch = Scratch::new().unwrap();
        let path = scratch.0.join("before.yaml");
        fs::write(&path, source).unwrap();
        let (origins, order) = ordered_selector_origins(source, true).unwrap();
        let mut values = typed_selectors(&path, &origins).unwrap();
        // Force unknown/inconsistent source attribution without guessing
        // native matching. The audit rejects even when the graph node is exact.
        values
            .get_mut("/robot/*")
            .unwrap()
            .insert("gain".into(), Value::Double(3.0_f64.to_bits()));
        assert!(audited_effective(&path, "/robot/controller", &order, &values).is_err());
    }

    #[test]
    fn bulk_save_groups_only_identical_impacts_and_preserves_overrides() {
        let source = concat!(
            "/**:\n  ros__parameters:\n    global: 1.0 # comment\n",
            "/robot/*:\n  ros__parameters:\n    gain: 1.0\n    scale: 1.0\n    offset: 1.0\n",
            "/robot/controller:\n  ros__parameters:\n    exact: 1.0\n",
            "/robot/sibling:\n  ros__parameters:\n    gain: 9.0\n",
        );
        let target = "/robot/controller";
        let nodes = [
            "/other/node".into(),
            target.into(),
            "/robot/future".into(),
            "/robot/sibling".into(),
        ];
        let changes =
            ["global", "gain", "scale", "offset", "exact"].map(|name| double_change(name, 2.0));
        let (_, _, winners) = read_tui_text(source, target).unwrap();
        let plan = save_reviewed_candidate(source, target, &changes, &winners, &nodes).unwrap();
        assert_eq!(plan.text, source.replace(": 1.0", ": 2.0"));
        assert_eq!(plan.impacts.len(), 4);
        let global = plan.impacts.iter().find(|g| g.selector == "/**").unwrap();
        assert_eq!(global.parameters, ["global"]);
        assert_eq!(global.affected, nodes);
        let exact = plan.impacts.iter().find(|g| g.selector == target).unwrap();
        assert_eq!(exact.parameters, ["exact"]);
        assert_eq!(exact.affected, [target]);
        assert_eq!(exact.unmatched, 3);
        let gain = plan
            .impacts
            .iter()
            .find(|g| g.parameters == ["gain"])
            .unwrap();
        assert_eq!(gain.selector, "/robot/*");
        assert_eq!(gain.affected, [target, "/robot/future"]);
        assert_eq!(gain.overridden, ["/robot/sibling"]);
        assert_eq!(gain.unmatched, 1);
        let group = plan
            .impacts
            .iter()
            .find(|g| g.parameters == ["offset", "scale"])
            .unwrap();
        assert_eq!(group.affected, [target, "/robot/future", "/robot/sibling"]);
        assert!(group.overridden.is_empty());
        assert_eq!(
            read_effective_text(&plan.text, "/robot/sibling").unwrap()["gain"],
            Value::Double(9.0_f64.to_bits())
        );

        let mut wrong = winners.clone();
        wrong.insert("gain".into(), "/**".into());
        assert!(save_reviewed_candidate(source, target, &changes, &wrong, &nodes).is_err());
        let mut duplicate = changes.to_vec();
        duplicate.push(double_change("gain", 3.0));
        assert!(save_reviewed_candidate(source, target, &duplicate, &winners, &nodes).is_err());
        let mut missing = changes.to_vec();
        missing.push(double_change("missing", 3.0));
        assert!(save_reviewed_candidate(source, target, &missing, &winners, &nodes).is_err());
        let mut invalid = changes.to_vec();
        invalid[0].value = ParameterValue {
            type_: 2,
            integer_value: 2,
            ..Default::default()
        };
        assert!(save_reviewed_candidate(source, target, &invalid, &winners, &nodes).is_err());
    }

    #[test]
    fn effective_save_updates_only_existing_winning_exact_value() {
        let shared = "/robot/**:\n  ros__parameters:\n    gain: 1.0 # shared\n    other: 7\n";
        assert!(
            save_effective_candidate(shared, "/robot/controller", &[double_change("gain", 2.0)])
                .is_err()
        );
        assert_eq!(
            save_effective_candidate(shared, "/robot/controller", &[]).unwrap(),
            shared
        );
        let source =
            format!("{shared}/robot/controller:\n  ros__parameters:\n    gain: 2.0 # exact\n");
        let candidate =
            save_effective_candidate(&source, "/robot/controller", &[double_change("gain", 3.0)])
                .unwrap();
        assert_eq!(
            candidate,
            source.replace("gain: 2.0 # exact", "gain: 3.0 # exact")
        );
        let old = read_effective_text(&source, "/robot/sibling").unwrap();
        assert_eq!(
            read_effective_text(&candidate, "/robot/sibling").unwrap(),
            old
        );
        assert_eq!(
            read_effective_text(&candidate, "/robot/controller").unwrap(),
            BTreeMap::from([
                ("gain".into(), Value::Double(3.0_f64.to_bits())),
                ("other".into(), Value::Int(7)),
            ])
        );
    }

    #[test]
    fn effective_save_refuses_shadowed_existing_exact_and_bad_type() {
        let shared = "/robot/**:\n  ros__parameters:\n    gain: 1.0\n";
        let shadowed = format!("/robot/controller:\n  ros__parameters:\n    gain: 4.0\n{shared}");
        assert!(
            save_effective_candidate(
                &shadowed,
                "/robot/controller",
                &[double_change("gain", 2.0)],
            )
            .is_err()
        );
        let missing = format!("{shared}/robot/controller:\n  ros__parameters:\n    other: 4\n");
        assert!(
            save_effective_candidate(&missing, "/robot/controller", &[double_change("gain", 2.0)])
                .is_err()
        );
        assert!(
            save_effective_candidate(shared, "/robot/*", &[double_change("gain", 2.0)],).is_err()
        );
        let wrong_type = Parameter {
            name: "gain".into(),
            value: ParameterValue {
                type_: 2,
                integer_value: 2,
                ..Default::default()
            },
        };
        assert!(save_effective_candidate(shared, "/robot/controller", &[wrong_type]).is_err());
        let duplicate = format!("{shared}{shared}");
        assert!(
            save_effective_candidate(
                &duplicate,
                "/robot/controller",
                &[double_change("gain", 2.0)],
            )
            .is_err()
        );
    }

    #[test]
    fn wildcard_provenance_uses_native_precedence_and_typed_source() {
        let source = concat!(
            "/robot/controller:\n  ros__parameters:\n    gain: 1.0\n    exact: 7\n",
            "/robot/**:\n  ros__parameters:\n    gain: 1.0\n    pid:\n      ki: 0.1\n",
            "/**/controller:\n  ros__parameters:\n    vals: [-0.0, 0.0]\n",
        );
        let (values, origins) =
            read_effective_text_impl(source, "/robot/controller", true).unwrap();
        assert_eq!(values["gain"], Value::Double(1.0_f64.to_bits()));
        assert_eq!(
            origins,
            BTreeMap::from([
                ("exact".into(), "/robot/controller".into()),
                ("gain".into(), "/robot/**".into()),
                ("pid.ki".into(), "/robot/**".into()),
                ("vals".into(), "/**/controller".into()),
            ])
        );
        let (_, origins) = read_effective_text_impl(source, "/robot/deep", true).unwrap();
        assert_eq!(
            origins,
            BTreeMap::from([
                ("gain".into(), "/robot/**".into()),
                ("pid.ki".into(), "/robot/**".into()),
            ])
        );
        assert!(
            read_effective_text_impl(
                "/**: {ros__parameters: {pid.kp: 1.0, pid: {kp: 1.0}}}",
                "/robot/controller",
                true,
            )
            .is_err()
        );
    }

    #[test]
    fn mismatched_provenance_is_unknown() {
        let effective = BTreeMap::from([("gain".into(), Value::Double(0.0_f64.to_bits()))]);
        let order = vec!["/**".to_owned(), "/robot/controller".to_owned()];
        let source_values = BTreeMap::from([
            (
                "/**".into(),
                BTreeMap::from([("gain".into(), Value::Double((-0.0_f64).to_bits()))]),
            ),
            (
                "/robot/controller".into(),
                BTreeMap::from([("gain".into(), Value::Double(0.0_f64.to_bits()))]),
            ),
        ]);
        let provenance = |selectors, selector: &str| {
            Some(native::Provenance {
                matched_selectors: order.clone(),
                selectors,
                origins: BTreeMap::from([("gain".into(), selector.into())]),
            })
        };
        assert!(
            verified_origins(
                &effective,
                &order,
                &source_values,
                provenance(order.clone(), "/**"),
            )
            .is_empty()
        );
        assert!(
            verified_origins(
                &effective,
                &order,
                &source_values,
                provenance(order.iter().rev().cloned().collect(), "/robot/controller"),
            )
            .is_empty()
        );
        assert_eq!(
            verified_origins(
                &effective,
                &order,
                &source_values,
                provenance(order.clone(), "/robot/controller"),
            )["gain"],
            "/robot/controller"
        );
        assert!(verified_origins(&effective, &order, &source_values, None).is_empty());
    }

    #[test]
    fn wildcard_read_follows_declaration_order_and_keeps_exact_write_subset() {
        let source = concat!(
            "/**:\n  ros__parameters:\n    gain: 1.0\n    all: true\n",
            "/robot/controller:\n  ros__parameters:\n    gain: 2.0\n    exact: 7\n",
            "/robot/*:\n  ros__parameters:\n    gain: 3.0\n",
            "/robot/**:\n  ros__parameters:\n    deep: 4\n",
        );
        let values = read_effective_text(source, "/robot/controller").unwrap();
        assert_eq!(values["gain"], Value::Double(3.0_f64.to_bits()));
        assert_eq!(values["all"], Value::Bool(true));
        assert_eq!(values["exact"], Value::Int(7));
        assert_eq!(values["deep"], Value::Int(4));
        let values = read_effective_text(source, "/robot/nested/controller").unwrap();
        assert_eq!(values["gain"], Value::Double(1.0_f64.to_bits()));
        assert_eq!(values["deep"], Value::Int(4));
        assert!(!values.contains_key("exact"));
        assert!(read_text(source, "/robot/controller").is_err());
        assert!(read_effective_text(source, "/robot/*").is_err());
        assert!(read_effective_text("/robot/*: {ros__parameters: {gain: 1.0}}", "/other").is_err());
        let reversed = concat!(
            "/robot/*:\n  ros__parameters:\n    gain: 3.0\n",
            "/robot/controller:\n  ros__parameters:\n    gain: 2.0\n",
        );
        assert_eq!(
            read_effective_text(reversed, "/robot/controller").unwrap()["gain"],
            Value::Double(2.0_f64.to_bits())
        );
        assert!(
            read_effective_text("/robot/n*: {ros__parameters: {gain: 1.0}}", "/robot/node")
                .is_err()
        );
        assert!(
            read_effective_text(
                "/**: {ros__parameters: {gain: &v 1.0, other: *v}}",
                "/robot/node"
            )
            .is_err()
        );
    }

    #[test]
    fn exact_origin_and_byte_local_replacement() {
        let source = "# keep\r\n/n:\r\n  ros__parameters:\r\n    nested:\r\n      kp: 1.0 # comment\r\n    other: 1.0";
        let map = origins(source).unwrap();
        let Location::Scalar(location) = &map["/n"]["nested.kp"] else {
            panic!("expected scalar origin");
        };
        let candidate = replace(source, location, "2.0").unwrap();
        assert_eq!(candidate, source.replace("kp: 1.0", "kp: 2.0"));
        assert!(replace(source, location, "2.0 # inject").is_err());
    }

    #[test]
    fn parameter_positions_point_to_value_or_first_array_item() {
        let source = concat!(
            "# コメント\r\n",
            "/n:\r\n  ros__parameters:\r\n",
            "    nested:\r\n      gain: 1.0\r\n",
            "    array:\r\n      - 1\r\n      - 2\r\n",
            "    flat.gain: 2.0\r\n",
            "/other:\r\n  ros__parameters:\r\n    array: [3, 4]\r\n",
        );
        for (node, name, line, col) in [
            ("/n", "nested.gain", 5, 13),
            ("/n", "array", 7, 9),
            ("/n", "flat.gain", 9, 16),
            ("/other", "array", 12, 13),
        ] {
            assert_eq!(
                parameter_position(source, node, name).unwrap(),
                SourcePosition {
                    line,
                    byte_column: col,
                    utf16_column: col,
                    plain_column: Some(col),
                }
            );
        }
        assert!(parameter_position(source, "/n", "absent").is_err());
        assert!(parameter_position(source, "/missing", "array").is_err());
        let ambiguous = "/n:\n  ros__parameters:\n    nested.gain: 1\n    nested:\n      gain: 2\n";
        assert!(parameter_position(ambiguous, "/n", "nested.gain").is_err());
        let flow = "/n: {ros__parameters: {label: \"試験😀\", target: 3}}";
        let before = &flow[..flow.find("3}").unwrap()];
        assert_eq!(
            parameter_position(flow, "/n", "target").unwrap(),
            SourcePosition {
                line: 1,
                byte_column: before.len() + 1,
                utf16_column: before.encode_utf16().count() + 1,
                plain_column: None,
            }
        );
    }

    #[test]
    fn wildcard_editor_position_follows_current_verified_winner() {
        let shared = "/**:\n  ros__parameters:\n    gain: 1.0\n/robot/*:\n  ros__parameters:\n    gain: 2.0\n";
        assert_eq!(
            parameter_position(shared, "/robot/drive", "gain")
                .unwrap()
                .line,
            6
        );
        let exact = format!("{shared}/robot/drive:\n  ros__parameters:\n    gain: 3.0\n");
        assert_eq!(
            parameter_position(&exact, "/robot/drive", "gain")
                .unwrap()
                .line,
            9
        );
        assert_eq!(
            parameter_position(&exact, "/robot/arm", "gain")
                .unwrap()
                .line,
            6
        );
        let later_shared = format!("{exact}/**/drive:\n  ros__parameters:\n    gain: 4.0\n");
        assert_eq!(
            parameter_position(&later_shared, "/robot/drive", "gain")
                .unwrap()
                .line,
            12
        );
        assert!(parameter_position(shared, "/robot/drive", "live_only").is_err());
        assert!(parameter_position(&format!("{shared}{shared}"), "/robot/drive", "gain").is_err());
    }

    #[test]
    fn array_edits_are_element_local_and_preserve_style() {
        let source = concat!(
            "# keep\r\n/n:\r\n  ros__parameters:\r\n",
            "    flow: [1.0, 0.0, 2.0] # keep flow\r\n",
            "    block:\r\n      - 'old' # keep item\r\n      - \"keep\"\r\n",
            "/other:\r\n  ros__parameters:\r\n    flow: [1.0, 0.0, 2.0]\r\n",
        );
        let map = origins(source).unwrap();
        let old = Value::Array(
            8,
            vec![
                Value::Double(1.0f64.to_bits()),
                Value::Double(0.0f64.to_bits()),
                Value::Double(2.0f64.to_bits()),
            ],
        );
        let new = Value::Array(
            8,
            vec![
                Value::Double(1.0f64.to_bits()),
                Value::Double((-0.0f64).to_bits()),
                Value::Double(3.0f64.to_bits()),
            ],
        );
        let mut edits = Vec::new();
        collect_edits(source, &map["/n"]["flow"], &old, &new, &mut edits).unwrap();
        assert_eq!(edits.len(), 2);
        let old = Value::Array(
            9,
            vec![Value::String("old".into()), Value::String("keep".into())],
        );
        let new = Value::Array(
            9,
            vec![
                Value::String("it's ready".into()),
                Value::String("keep".into()),
            ],
        );
        collect_edits(source, &map["/n"]["block"], &old, &new, &mut edits).unwrap();
        assert_eq!(edits.len(), 3);
        let candidate = replace_many(source, edits).unwrap();
        let expected = source
            .replacen("[1.0, 0.0, 2.0]", "[1.0, -0.0, 3.0]", 1)
            .replace("'old'", "'it''s ready'");
        assert_eq!(candidate, expected);

        let mut edits = Vec::new();
        let different_length = Value::Array(9, vec![Value::String("new".into())]);
        collect_edits(
            source,
            &map["/n"]["block"],
            &old,
            &different_length,
            &mut edits,
        )
        .unwrap();
        let resized = replace_many(source, edits).unwrap();
        assert!(resized.contains("      - 'new'\r\n/other:"));
    }

    #[test]
    fn resize_arrays_preserves_delimiters_and_surrounding_source() {
        for (source, expected) in [
            (
                "/n:\n  ros__parameters:\n    a: [1, 2] # keep\n    b: 1\n",
                "/n:\n  ros__parameters:\n    a: [1, 3, 4] # keep\n    b: 1\n",
            ),
            (
                "/n:\r\n  ros__parameters:\r\n    a:\r\n      - 1\r\n      - 2\r\n    b: 1\r\n",
                "/n:\r\n  ros__parameters:\r\n    a:\r\n      - 1\r\n      - 3\r\n      - 4\r\n    b: 1\r\n",
            ),
            (
                "/n:\n  ros__parameters:\n    a: [1,2,]\n",
                "/n:\n  ros__parameters:\n    a: [1,3,4,]\n",
            ),
        ] {
            let old = Value::Array(7, vec![Value::Int(1), Value::Int(2)]);
            let new = Value::Array(7, vec![Value::Int(1), Value::Int(3), Value::Int(4)]);
            let map = origins(source).unwrap();
            let mut edits = Vec::new();
            collect_edits(source, &map["/n"]["a"], &old, &new, &mut edits).unwrap();
            let candidate = replace_many(source, edits).unwrap();
            assert_eq!(candidate, expected);
            let map = origins(&candidate).unwrap();
            let short = Value::Array(7, vec![Value::Int(1)]);
            let mut edits = Vec::new();
            collect_edits(&candidate, &map["/n"]["a"], &new, &short, &mut edits).unwrap();
            let reduced = replace_many(&candidate, edits).unwrap();
            let map = origins(&reduced).unwrap();
            let mut edits = Vec::new();
            collect_edits(
                &reduced,
                &map["/n"]["a"],
                &short,
                &Value::Array(7, vec![]),
                &mut edits,
            )
            .unwrap_err();
            assert!(edits.is_empty());
            assert!(
                !reduced.contains("3") && !reduced.contains("4"),
                "{reduced}"
            );
        }
    }

    #[test]
    fn resize_preserves_comments_when_appending_and_rewrites_other_cases() {
        for (source, appended, reduced) in [
            (
                "/n:\n  ros__parameters:\n    a: [1, # keep\n        2] # outer\n",
                "/n:\n  ros__parameters:\n    a: [1, # keep\n        2, 3] # outer\n",
                "/n:\n  ros__parameters:\n    a: [1] # outer\n",
            ),
            (
                "/n:\n  ros__parameters:\n    a: # outer\n      - 1 # keep\n      - 2 # keep two\n    b: 9\n",
                "/n:\n  ros__parameters:\n    a: # outer\n      - 1 # keep\n      - 2 # keep two\n      - 3\n    b: 9\n",
                "/n:\n  ros__parameters:\n    a: # outer\n      - 1\n    b: 9\n",
            ),
        ] {
            let old = Value::Array(7, vec![Value::Int(1), Value::Int(2)]);
            let map = origins(source).unwrap();
            for (new, expected) in [
                (
                    Value::Array(7, vec![Value::Int(1), Value::Int(2), Value::Int(3)]),
                    appended,
                ),
                (Value::Array(7, vec![Value::Int(1)]), reduced),
            ] {
                let mut edits = Vec::new();
                collect_edits(source, &map["/n"]["a"], &old, &new, &mut edits).unwrap();
                assert_eq!(replace_many(source, edits).unwrap(), expected);
                origins(expected).unwrap();
            }
        }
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
