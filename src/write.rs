//! Shared write execution and typed CLI/TUI preview plans. No terminal I/O.
use crate::{
    DISCOVERY, POLL, RESPONSE, Result, apply, compare, discover_names, discover_shared_names,
    files, fqn, local_ros, preview, read_live, render, save,
};
use rclrs::*;
use ros_env::rcl_interfaces::{
    msg::{Parameter, ParameterValue},
    srv::{
        GetParameters, GetParameters_Request, GetParameters_Response, SetParametersAtomically,
        SetParametersAtomically_Request, SetParametersAtomically_Response,
    },
};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

type Parameters = BTreeMap<String, ParameterValue>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Apply,
    Save,
    SaveShared,
}
impl Direction {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Apply => "Apply: File YAML -> Live ROS",
            Self::Save => "Save: File YAML <- Live ROS",
            Self::SaveShared => "Save shared: YAML selector <- Live ROS",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Scope {
    All,
    // Bulk TUI Save: only winning exact definitions, never shared.
    ExactDefinitions,
    Parameter(String),
    SharedParameter { name: String, selector: String },
    // Explicit bulk Save including shared winners, from the selected node.
    SharedAll,
}

impl Scope {
    fn file_parameters(&self, mut file: Parameters) -> Result<Parameters> {
        match self {
            Self::All | Self::ExactDefinitions | Self::SharedAll => Ok(file),
            Self::Parameter(name) | Self::SharedParameter { name, .. } => {
                let value = file
                    .remove(name)
                    .ok_or_else(|| format!("parameter {name:?} no longer exists in YAML"))?;
                Ok(BTreeMap::from([(name.clone(), value)]))
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct ModeChanged;
impl std::fmt::Display for ModeChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("YAML mode changed since comparison; refresh first")
    }
}
impl std::error::Error for ModeChanged {}

enum Source {
    Apply(files::ReadSource),
    Save(files::Source),
}

pub(super) struct Plan {
    path: PathBuf,
    target: String,
    direction: Direction,
    effective: bool,
    source: Source,
    file: Parameters,
    live: Parameters,
    changes: Vec<Parameter>,
    candidate: Option<String>,
    shared_graph: Option<Vec<String>>,
    description: String,
    skipped_shared: usize,
}

// TUI saves use the same compact value list. Shared changes additionally show
// each verified winning definition and its visible impact; the review is
// derived from the actual candidate, never a second planning pass.
fn compact_save_review(
    path: &Path,
    target: &str,
    file: &Parameters,
    changes: &[Parameter],
    impact: Option<&preview::SharedCandidate>,
    skipped: &[(String, String)],
) -> Result<String> {
    let mut description = String::new();
    let mut pending: BTreeMap<_, _> = changes
        .iter()
        .map(|change| (change.name.as_str(), &change.value))
        .collect();
    if pending.len() != changes.len() {
        return Err("duplicate changes in Save review; file not saved".into());
    }
    writeln!(&mut description, "File: {path:?}\nNode: {target}")?;
    if impact.is_some_and(|review| review.impacts.iter().any(|group| group.selector != target)) {
        writeln!(
            &mut description,
            "Warning: Visible nodes only; future matching nodes may be affected."
        )?;
    }
    writeln!(&mut description, "YAML only; no live ROS writes.")?;
    if save::has_resize(file, changes) {
        writeln!(&mut description, "Warning: {}", save::RESIZE_WARNING)?;
    }
    if let Some(impact) = impact {
        for group in &impact.impacts {
            let shared = group.selector != target;
            writeln!(
                &mut description,
                "\n{}{}",
                group.selector,
                if shared { "  [shared]" } else { "" }
            )?;
            for name in &group.parameters {
                let value = pending
                    .remove(name.as_str())
                    .ok_or("missing or repeated change in shared review; file not saved")?;
                append_save_value(&mut description, file, name, value)?;
            }
            // An exact selector identifies its only affected node already.
            if shared {
                writeln!(
                    &mut description,
                    "  Affected ({}): {}",
                    group.affected.len(),
                    group.affected.join(", ")
                )?;
                if !group.overridden.is_empty() {
                    writeln!(
                        &mut description,
                        "  Overridden ({}): {}",
                        group.overridden.len(),
                        group.overridden.join(", ")
                    )?;
                }
                if group.unmatched != 0 {
                    writeln!(&mut description, "  Unmatched: {}", group.unmatched)?;
                }
            }
        }
    } else if !changes.is_empty() {
        writeln!(&mut description)?;
        for (name, value) in std::mem::take(&mut pending) {
            append_save_value(&mut description, file, name, value)?;
        }
    }
    if !skipped.is_empty() {
        writeln!(
            &mut description,
            "\nSkipped shared parameters ({}):",
            skipped.len()
        )?;
        let mut by_origin = BTreeMap::<_, Vec<_>>::new();
        for (name, origin) in skipped {
            by_origin.entry(origin).or_default().push(name.as_str());
        }
        for (origin, names) in by_origin {
            writeln!(&mut description, "  {origin}: {}", names.join(", "))?;
        }
        writeln!(&mut description, "Shift+S: review all definitions")?;
    }
    if !pending.is_empty() {
        return Err("Save review is incomplete; file not saved".into());
    }
    Ok(description)
}

fn append_save_value(
    description: &mut String,
    file: &Parameters,
    name: &str,
    value: &ParameterValue,
) -> Result<()> {
    let (_, before) = render(file.get(name).ok_or("missing original parameter")?)?;
    let (_, after) = render(value)?;
    writeln!(description, "  {name}: {before} → {after}")?;
    Ok(())
}

impl Plan {
    pub(super) fn prepare(
        path: &Path,
        target: &str,
        direction: Direction,
        scope: Scope,
        expected_effective: bool,
    ) -> Result<(Self, Vec<compare::ComparisonRow>)> {
        Self::prepare_impl(path, target, direction, scope, Some(expected_effective))
    }

    pub(super) fn prepare_cli(
        path: &Path,
        target: &str,
        direction: Direction,
        scope: Scope,
    ) -> Result<Self> {
        Self::prepare_impl(path, target, direction, scope, None).map(|(plan, _)| plan)
    }

    fn prepare_impl(
        path: &Path,
        target: &str,
        direction: Direction,
        scope: Scope,
        expected_effective: Option<bool>,
    ) -> Result<(Self, Vec<compare::ComparisonRow>)> {
        let shared_selector = match (&scope, direction) {
            (Scope::SharedParameter { selector, .. }, Direction::SaveShared)
                if expected_effective != Some(false) =>
            {
                Some(selector.as_str())
            }
            (Scope::SharedAll, Direction::SaveShared) if expected_effective == Some(true) => None,
            (Scope::SharedParameter { .. } | Scope::SharedAll, _) | (_, Direction::SaveShared) => {
                return Err("shared Save requires explicit shared scope".into());
            }
            _ => None,
        };
        let source = match direction {
            Direction::Apply => Source::Apply(files::ReadSource::open(path)?),
            Direction::Save | Direction::SaveShared => Source::Save(files::Source::open(path)?),
        };
        let text = match &source {
            Source::Apply(s) => s.text(),
            Source::Save(s) => s.text(),
        };
        let (values, effective, origins) = preview::read_tui_text(text, target)?;
        if expected_effective.is_some_and(|expected| effective != expected) {
            return Err(ModeChanged.into());
        }
        if shared_selector.is_some() && !effective {
            return Err("shared Save requires a wildcard YAML source".into());
        }
        if let Scope::SharedParameter { name, selector } = &scope {
            if origins.get(name) != Some(selector) {
                return Err("selected parameter does not have the requested winning shared origin; file not saved".into());
            }
        }
        let file = values
            .into_iter()
            .map(|(name, value)| Ok((name, compare::into_ros(value)?)))
            .collect::<Result<Parameters>>()?;
        let (_context, mut executor, node, local_name) = local_ros()?;
        let mut graph = discover_names(
            &mut executor,
            &node,
            &local_name,
            Duration::from_millis(300),
        )?;
        let (names, values) = read_live(&mut executor, &node, target, &graph)?;
        let live: Parameters = names.into_iter().zip(values).collect();
        let rows = if expected_effective.is_some() {
            let mut rows = compare::comparison_rows(&file, &live)?;
            for row in &mut rows {
                row.origin = origins.get(&row.name).cloned();
            }
            rows
        } else {
            Vec::new()
        };
        // Restrict plan, live recheck and apply readback to the exact scope.
        // Save still validates the entire candidate YAML typed map and source bytes.
        let mut file = scope.file_parameters(file)?;
        if effective && file.keys().any(|name| !origins.contains_key(name)) {
            return Err("Effective YAML source attribution is unknown; no write".into());
        }
        // Filter only verified shared origins, before Save validates live values.
        // An unknown origin never becomes an implicit skip.
        let mut skipped = Vec::new();
        if effective && direction == Direction::Save && scope == Scope::ExactDefinitions {
            for (name, value) in &file {
                if origins.get(name).is_some_and(|origin| origin != target)
                    && live
                        .get(name)
                        .is_none_or(|other| !compare::same(value, other))
                {
                    skipped.push((name.clone(), origins[name].clone()));
                }
            }
            file.retain(|name, _| origins.get(name).is_some_and(|origin| origin == target));
        }
        let mut shared_impact = None;
        let (changes, candidate, original) = match &source {
            Source::Apply(_) => (apply::plan(&file, &live)?, None, &live),
            Source::Save(s) => {
                let changes = save::plan(&file, &live)?;
                if shared_selector.is_some() && changes.len() != 1 {
                    return Err("shared Save requires one different typed parameter".into());
                }
                let candidate = if direction == Direction::SaveShared && !changes.is_empty() {
                    // The read service can appear before the graph settles. Use a
                    // longer, fresh bounded observation for the shared scope.
                    graph = discover_shared_names(
                        &mut executor,
                        &node,
                        &local_name,
                        Duration::from_secs(2),
                    )?;
                    let result = if let Some(selector) = shared_selector {
                        let [change] = changes.as_slice() else {
                            return Err("shared Save requires one different typed parameter".into());
                        };
                        preview::save_shared_candidate(s.text(), target, selector, change, &graph)?
                    } else {
                        preview::save_reviewed_candidate(
                            s.text(),
                            target,
                            &changes,
                            &origins,
                            &graph,
                        )?
                    };
                    // Recheck the selected live input and graph before showing the confirmation.
                    let observed = read_service!(
                        executor,
                        node,
                        target,
                        "get_parameters",
                        GetParameters,
                        GetParameters_Response,
                        GetParameters_Request {
                            names: file.keys().cloned().collect()
                        }
                    );
                    save::recheck(&file, &live, &observed.values)?;
                    let current =
                        discover_shared_names(&mut executor, &node, &local_name, Duration::ZERO)?;
                    verify_shared_graph(&graph, &current)?;
                    s.recheck()?;
                    let candidate = result.text.clone();
                    shared_impact = Some(result);
                    candidate
                } else if effective {
                    preview::save_effective_candidate(s.text(), target, &changes)?
                } else {
                    preview::save_candidate(s.text(), target, &changes)?
                };
                (changes, Some(candidate), &file)
            }
        };
        // Keep CLI dry-run output and confirmation semantics unchanged.
        let description = if expected_effective.is_some() && direction != Direction::Apply {
            compact_save_review(
                path,
                target,
                &file,
                &changes,
                shared_impact.as_ref(),
                &skipped,
            )?
        } else {
            let mut description = String::new();
            if effective {
                if direction == Direction::Apply {
                    writeln!(
                        &mut description,
                        "Effective YAML -> selected live node: {target}\nNo YAML changes; other nodes unchanged.\n"
                    )?;
                } else if let Some(impact) = &shared_impact {
                    if scope == Scope::SharedAll {
                        writeln!(
                            &mut description,
                            "Warning: Save exact and shared definitions from live node {target}\n\
                             Scope: all winning definitions for the selected node\n\
                             No live ROS writes. Future matching nodes may also be affected."
                        )?;
                    } else {
                        writeln!(
                            &mut description,
                            "Warning: Save shared definition from live node {target}\nShared selector: {}\nNo live ROS writes. Future matching nodes may also be affected.",
                            shared_selector.ok_or("missing shared selector")?
                        )?;
                    }
                    for group in &impact.impacts {
                        if scope == Scope::SharedAll {
                            writeln!(
                                &mut description,
                                "{} selector: {}",
                                if group.selector == target {
                                    "Exact"
                                } else {
                                    "Shared"
                                },
                                group.selector
                            )?;
                            writeln!(
                                &mut description,
                                "Parameters: {}",
                                group.parameters.join(", ")
                            )?;
                        }
                        writeln!(
                            &mut description,
                            "Visible nodes whose YAML value changes ({}):",
                            group.affected.len()
                        )?;
                        for name in &group.affected {
                            writeln!(&mut description, "  {name}")?;
                        }
                        writeln!(
                            &mut description,
                            "Matching but overridden ({}):",
                            group.overridden.len()
                        )?;
                        for name in &group.overridden {
                            writeln!(&mut description, "  {name}")?;
                        }
                        writeln!(
                            &mut description,
                            "Visible nodes not matched: {}\n",
                            group.unmatched
                        )?;
                    }
                } else {
                    writeln!(
                        &mut description,
                        "Effective YAML <- selected live node: {target}\nSave only the concrete node's YAML definition."
                    )?;
                    writeln!(&mut description, "Update winning exact selector: {target}")?;
                    writeln!(
                        &mut description,
                        "Shared definitions unchanged; applies on future startup of this node.\nNo live ROS writes; other nodes unchanged.\n"
                    )?;
                }
                if scope == Scope::ExactDefinitions {
                    writeln!(&mut description, "Scope: winning exact definitions only")?;
                    writeln!(
                        &mut description,
                        "Skipped shared parameters ({}):",
                        skipped.len()
                    )?;
                    for (name, origin) in &skipped {
                        writeln!(&mut description, "  {name:?} ({origin})")?;
                    }
                    if !skipped.is_empty() {
                        writeln!(
                            &mut description,
                            "Use Shift+S to review all definitions, or open parameter details.\n"
                        )?;
                    }
                } else if scope == Scope::All {
                    writeln!(
                        &mut description,
                        "Scope: all effective parameters for this node only\n"
                    )?;
                }
            }
            if let Scope::Parameter(name) | Scope::SharedParameter { name, .. } = &scope {
                writeln!(&mut description, "Scope: parameter {name:?} only\n")?;
            }
            if direction != Direction::Apply && save::has_resize(&file, &changes) {
                writeln!(&mut description, "Warning: {}\n", save::RESIZE_WARNING)?;
            }
            for change in &changes {
                let current = original
                    .get(&change.name)
                    .ok_or("missing original parameter")?;
                let (kind, before) = render(current)?;
                let (_, after) = render(&change.value)?;
                if scope == Scope::SharedAll {
                    writeln!(
                        &mut description,
                        "Defined by: {}",
                        origins.get(&change.name).ok_or("missing reviewed origin")?
                    )?;
                }
                writeln!(
                    &mut description,
                    "{:?} ({kind})\n  Before: {before}\n  After:  {after}\n",
                    change.name
                )?;
                // Keep the whole plan inspectable within the TUI scroll range.
                if expected_effective.is_some() && description.len() > 32 * 1024 {
                    return Err(if scope == Scope::SharedAll {
                        "TUI preview too large; save individual parameters"
                    } else {
                        "TUI preview too large; use the explicit CLI dry-run and confirmation"
                    }
                    .into());
                }
            }
            writeln!(&mut description, "File: {path:?}\nNode: {target}")?;
            description
        };
        if expected_effective.is_some() && description.len() > 32 * 1024 {
            return Err(if scope == Scope::SharedAll {
                "TUI preview too large; save individual parameters"
            } else {
                "TUI preview too large; use the explicit CLI dry-run and confirmation"
            }
            .into());
        }
        Ok((
            Self {
                path: path.to_owned(),
                target: target.to_owned(),
                direction,
                effective,
                source,
                file,
                live,
                changes,
                candidate,
                shared_graph: shared_impact.map(|_| graph),
                description,
                skipped_shared: skipped.len(),
            },
            rows,
        ))
    }

    pub(super) fn direction(&self) -> Direction {
        self.direction
    }
    pub(super) fn effective(&self) -> bool {
        self.effective
    }
    pub(super) fn count(&self) -> usize {
        self.changes.len()
    }
    pub(super) fn skipped_shared(&self) -> usize {
        self.skipped_shared
    }
    pub(super) fn description(&self) -> &str {
        &self.description
    }

    pub(super) fn array_resize(&self) -> bool {
        self.direction != Direction::Apply && save::has_resize(&self.file, &self.changes)
    }

    pub(super) fn write_cli_values(&self, out: impl std::io::Write) -> Result<()> {
        let original = if self.direction == Direction::Apply {
            &self.live
        } else {
            &self.file
        };
        apply::write_plan(&self.changes, original, out)
    }

    // Consume the exact reviewed plan; never re-plan or retry after confirmation.
    pub(super) fn execute(self) -> Result<String> {
        if self.changes.is_empty() {
            return Err("empty plan; no write".into());
        }
        let (_context, mut executor, node, local_name) = local_ros()?;
        match self.source {
            Source::Apply(source) => execute_apply(
                &mut executor,
                &node,
                &self.target,
                &self.file,
                &self.live,
                self.changes,
                || source.recheck(),
            ),
            Source::Save(source) if self.direction == Direction::SaveShared => {
                let graph = self.shared_graph.ok_or("missing shared graph snapshot")?;
                source.recheck()?;
                let observed_graph = discover_shared_names(
                    &mut executor,
                    &node,
                    &local_name,
                    Duration::from_secs(2),
                )?;
                let observed = read_service!(
                    executor,
                    node,
                    &self.target,
                    "get_parameters",
                    GetParameters,
                    GetParameters_Response,
                    GetParameters_Request {
                        names: self.file.keys().cloned().collect()
                    }
                );
                save::recheck(&self.file, &self.live, &observed.values)?;
                verify_shared_graph(&graph, &observed_graph)?;
                let final_graph =
                    discover_shared_names(&mut executor, &node, &local_name, Duration::ZERO)?;
                verify_shared_graph(&graph, &final_graph)?;
                source.commit(self.candidate.as_deref().ok_or("missing save candidate")?)?;
                Ok(format!(
                    "saved shared definition{} to {:?}",
                    if self.changes.len() == 1 { "" } else { "s" },
                    self.path
                ))
            }
            Source::Save(source) => execute_save(
                &mut executor,
                &node,
                &self.target,
                &self.file,
                &self.live,
                &source,
                self.candidate.as_deref().ok_or("missing save candidate")?,
                self.changes.len(),
                &self.path,
            ),
        }
    }
}

fn verify_shared_graph(reviewed: &[String], observed: &[String]) -> Result<()> {
    if reviewed == observed {
        return Ok(());
    }
    let added = observed.iter().find(|name| !reviewed.contains(name));
    let removed = reviewed.iter().find(|name| !observed.contains(name));
    Err(format!(
        "visible graph changed since shared preview; file not saved (added: {added:?}; removed: {removed:?})"
    )
    .into())
}

// These functions are also the existing CLI's final execution path. They
// retain the service timeouts, rejection semantics, atomic writes and readback.
pub(super) fn execute_apply(
    executor: &mut Executor,
    node: &Node,
    target: &str,
    file: &Parameters,
    live: &Parameters,
    plan: Vec<Parameter>,
    check_source: impl FnOnce() -> Result<()>,
) -> Result<String> {
    // The ROS graph is only an observation. Abort when the target is
    // missing or duplicated; this is not a uniqueness guarantee.
    let service_name = format!("{target}/set_parameters_atomically");
    let client = node.create_client::<SetParametersAtomically>(service_name.as_str())?;
    let end = Instant::now() + DISCOVERY;
    loop {
        let count = node
            .get_node_names()?
            .iter()
            .filter(|entry| fqn(&entry.namespace, &entry.name) == target)
            .take(2)
            .count();
        if count > 1 {
            return Err(format!("multiple visible nodes match {target}; no update sent").into());
        }
        if count == 1 && client.service_is_ready()? {
            break;
        }
        if Instant::now() >= end {
            return Err(format!(
                "write service or unique visible node unavailable: {service_name}; no update sent"
            )
            .into());
        }
        executor
            .spin(SpinOptions::spin_once().timeout(POLL))
            .timeout_ok()
            .first_error()?;
    }

    // Recheck the preflight observation immediately before the request.
    // No compare-and-set primitive exists, so a race can still occur.
    let observed = read_service!(
        executor,
        node,
        target,
        "get_parameters",
        GetParameters,
        GetParameters_Response,
        GetParameters_Request {
            names: file.keys().cloned().collect()
        }
    );
    apply::recheck(file, live, &observed.values)?;
    check_source()?;
    let count = node
        .get_node_names()?
        .iter()
        .filter(|entry| fqn(&entry.namespace, &entry.name) == target)
        .take(2)
        .count();
    if count != 1 {
        return Err(
            format!("target graph entry changed before update: {target}; no update sent").into(),
        );
    }

    // Send exactly once. Any unconfirmed response is ambiguous, even
    // if a later read happens to look unchanged.
    let count = plan.len();
    let (tx, rx) = mpsc::channel();
    let pending = client.call_then(
        SetParametersAtomically_Request { parameters: plan },
        move |response: SetParametersAtomically_Response| {
            let _ = tx.send(response);
        },
    ).map_err(|e| format!("write outcome unknown after send attempt: {e:?}; compare before deciding whether to retry"))?;
    executor
        .spin(
            SpinOptions::new()
                .timeout(RESPONSE)
                .until_promise_resolved(pending),
        )
        .timeout_ok()
        .first_error()
        .map_err(|e| {
            format!("write outcome unknown: {e:?}; compare before deciding whether to retry")
        })?;
    let response = rx.try_recv().map_err(
        |_| "write outcome unknown: response timed out; compare before deciding whether to retry",
    )?;
    if !response.result.successful {
        return Err(format!("atomic update rejected: {:?}", response.result.reason).into());
    }

    // A successful response is not an atomic compare-and-set. Verify
    // every file parameter and report any failure without compensating writes.
    let readback = (|| -> Result<_> {
        let reply = read_service!(
            executor,
            node,
            target,
            "get_parameters",
            GetParameters,
            GetParameters_Response,
            GetParameters_Request {
                names: file.keys().cloned().collect()
            }
        );
        apply::verify(file, &reply.values)
    })();
    readback.map_err(|e| format!("atomic update accepted, but readback verification failed: {e}; no automatic retry or rollback"))?;
    Ok(format!(
        "applied {count} parameter(s); verified {} file parameter(s)",
        file.len()
    ))
}

pub(super) fn execute_save(
    executor: &mut Executor,
    node: &Node,
    target: &str,
    file: &Parameters,
    live: &Parameters,
    source: &files::Source,
    candidate: &str,
    changes_count: usize,
    path: &Path,
) -> Result<String> {
    // Service discovery can precede node graph discovery. Give the
    // graph the same bounded observation window as apply, refusing duplicates.
    let end = Instant::now() + DISCOVERY;
    loop {
        let count = node
            .get_node_names()?
            .iter()
            .filter(|entry| fqn(&entry.namespace, &entry.name) == target)
            .take(2)
            .count();
        if count > 1 {
            return Err(format!("multiple visible nodes match {target}; file not saved").into());
        }
        if count == 1 {
            break;
        }
        if Instant::now() >= end {
            return Err(
                format!("unique visible node unavailable: {target}; file not saved").into(),
            );
        }
        executor
            .spin(SpinOptions::spin_once().timeout(POLL))
            .timeout_ok()
            .first_error()?;
    }
    // Check the live observation again immediately before file commit.
    // The ROS graph and the file replacement still have race windows.
    let observed = read_service!(
        executor,
        node,
        target,
        "get_parameters",
        GetParameters,
        GetParameters_Response,
        GetParameters_Request {
            names: file.keys().cloned().collect()
        }
    );
    save::recheck(file, live, &observed.values)?;
    let count = node
        .get_node_names()?
        .iter()
        .filter(|entry| fqn(&entry.namespace, &entry.name) == target)
        .take(2)
        .count();
    if count != 1 {
        return Err(
            format!("target graph entry changed before save: {target}; file not saved").into(),
        );
    }
    source.commit(candidate)?;
    Ok(format!("saved {changes_count} parameter(s) to {path:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(n: i64) -> ParameterValue {
        ParameterValue {
            type_: 2,
            integer_value: n,
            ..Default::default()
        }
    }

    #[test]
    fn compact_review_groups_values_and_keeps_all_affected_nodes() {
        let target = "/robot/controller";
        let file = Parameters::from([
            ("gain".into(), value(1)),
            ("scale".into(), value(2)),
            ("exact".into(), value(3)),
        ]);
        let changes = [
            Parameter {
                name: "gain".into(),
                value: value(4),
            },
            Parameter {
                name: "scale".into(),
                value: value(5),
            },
            Parameter {
                name: "exact".into(),
                value: value(6),
            },
        ];
        let mut impact = preview::SharedCandidate {
            text: String::new(),
            impacts: vec![
                preview::DefinitionImpact {
                    selector: "/robot/*".into(),
                    parameters: vec!["gain".into(), "scale".into()],
                    affected: vec![target.into(), "/robot/drive".into()],
                    overridden: vec!["/robot/sibling".into()],
                    unmatched: 1,
                },
                preview::DefinitionImpact {
                    selector: target.into(),
                    parameters: vec!["exact".into()],
                    affected: vec![target.into()],
                    overridden: vec![],
                    unmatched: 3,
                },
            ],
        };
        let text = compact_save_review(
            Path::new("robot.yaml"),
            target,
            &file,
            &changes,
            Some(&impact),
            &[],
        )
        .unwrap();
        assert_eq!(text.matches("/robot/*  [shared]").count(), 1);
        assert_eq!(text.matches("\n/robot/controller\n").count(), 1);
        assert!(text.contains("gain: 1 → 4\n  scale: 2 → 5"));
        assert!(text.contains("exact: 3 → 6"));
        assert!(text.contains("Affected (2): /robot/controller, /robot/drive"));
        assert!(text.contains("Overridden (1): /robot/sibling"));
        assert!(text.contains("Unmatched: 1"));
        assert!(!text.contains("Unmatched: 3"));
        assert!(!text.contains("Defined by:"));
        assert!(text.contains("future matching nodes may be affected"));
        assert!(text.contains("YAML only; no live ROS writes."));
        impact.impacts[0].parameters.pop();
        assert!(
            compact_save_review(
                Path::new("robot.yaml"),
                target,
                &file,
                &changes,
                Some(&impact),
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn compact_exact_save_has_no_redundant_impact_and_groups_skipped_shared() {
        let target = "/robot/controller";
        let file = Parameters::from([("gain".into(), value(1))]);
        let changes = [Parameter {
            name: "gain".into(),
            value: value(2),
        }];
        let skipped = [
            ("label".into(), "/robot/*".into()),
            ("scale".into(), "/robot/*".into()),
        ];
        let text = compact_save_review(
            Path::new("robot.yaml"),
            target,
            &file,
            &changes,
            None,
            &skipped,
        )
        .unwrap();
        assert!(text.contains("File: \"robot.yaml\""));
        assert_eq!(text.matches(target).count(), 1);
        assert!(text.contains("gain: 1 → 2"));
        assert!(text.contains("Skipped shared parameters (2):\n  /robot/*: label, scale"));
        assert!(text.contains("Shift+S: review all definitions"));
        assert!(!text.contains("Affected"));
        assert!(!text.contains("Warning: Visible"));
        let plain =
            compact_save_review(Path::new("robot.yaml"), target, &file, &changes, None, &[])
                .unwrap();
        assert!(!plain.contains("Skipped"));
        assert!(!plain.contains("Defined by"));
    }

    #[test]
    fn selected_scope_plans_checks_and_verifies_only_exact_name() {
        let file = Parameters::from([
            ("gain".into(), value(1)),
            ("gain.extra".into(), value(2)),
            ("unrelated".into(), value(3)),
        ]);
        // Missing unrelated value must not block an explicit single-parameter plan.
        let live = Parameters::from([("gain".into(), value(4)), ("gain.extra".into(), value(5))]);
        assert!(apply::plan(&file, &live).is_err());
        assert!(save::plan(&file, &live).is_err());
        let selected = Scope::Parameter("gain".into())
            .file_parameters(file.clone())
            .unwrap();
        let apply = apply::plan(&selected, &live).unwrap();
        let save = save::plan(&selected, &live).unwrap();
        assert_eq!(apply.len(), 1);
        assert_eq!(save.len(), 1);
        assert_eq!(apply[0].name, "gain");
        assert_eq!(save[0].name, "gain");
        assert_eq!(apply[0].value.integer_value, 1);
        assert_eq!(save[0].value.integer_value, 4);
        apply::recheck(&selected, &live, &[value(4)]).unwrap();
        save::recheck(&selected, &live, &[value(4)]).unwrap();
        assert!(apply::recheck(&selected, &live, &[value(5)]).is_err());
        assert!(save::recheck(&selected, &live, &[value(5)]).is_err());
        apply::verify(&selected, &[value(1)]).unwrap();
        assert!(apply::verify(&selected, &[value(4)]).is_err());
        assert!(
            Scope::Parameter("missing".into())
                .file_parameters(file)
                .is_err()
        );
    }
}
