//! Dependency graph ordering and parallel observe / plan / apply engine.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use petgraph::graph::{DiGraph, NodeIndex};

use crate::ctx::Ctx;
use crate::error::{CoreError, CoreResult};
use crate::resource::{
    ApplyReport, ObservedResource, Plan, PlannedAction, Resource, ResourceId, ResourceResult,
};

/// Directed acyclic dependency graph over [`ResourceId`]s.
///
/// An edge `A -> B` means `A` must execute before `B`.
#[derive(Debug, Default)]
pub struct DependencyGraph {
    graph: DiGraph<ResourceId, ()>,
    indices: BTreeMap<ResourceId, NodeIndex>,
}

impl DependencyGraph {
    /// Create an empty dependency graph.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensure a node exists for `id` and return its graph index.
    pub fn add_node(&mut self, id: ResourceId) -> NodeIndex {
        if let Some(&idx) = self.indices.get(&id) {
            return idx;
        }
        let idx = self.graph.add_node(id.clone());
        self.indices.insert(id, idx);
        idx
    }

    /// Record that `dependent` depends on `dependency` (`dependency` runs first).
    pub fn add_dependency(&mut self, dependent: ResourceId, dependency: ResourceId) {
        let dep_idx = self.add_node(dependency);
        let node_idx = self.add_node(dependent);
        if !self.graph.contains_edge(dep_idx, node_idx) {
            self.graph.add_edge(dep_idx, node_idx, ());
        }
    }

    /// Return a deterministic topological ordering (Kahn's algorithm with lexicographic tie-breaking).
    pub fn topological_order(&self) -> CoreResult<Vec<ResourceId>> {
        let mut in_degree: BTreeMap<NodeIndex, usize> = BTreeMap::new();
        for idx in self.graph.node_indices() {
            in_degree.insert(
                idx,
                self.graph
                    .neighbors_directed(idx, petgraph::Direction::Incoming)
                    .count(),
            );
        }

        let mut ready: BTreeSet<(ResourceId, NodeIndex)> = BTreeSet::new();
        for (&idx, &deg) in &in_degree {
            if deg == 0 {
                ready.insert((self.graph[idx].clone(), idx));
            }
        }

        let mut ordered = Vec::with_capacity(self.graph.node_count());
        while let Some((id, idx)) = ready.pop_first() {
            ordered.push(id);
            for neighbor in self
                .graph
                .neighbors_directed(idx, petgraph::Direction::Outgoing)
            {
                if let Some(deg) = in_degree.get_mut(&neighbor) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert((self.graph[neighbor].clone(), neighbor));
                    }
                }
            }
        }

        if ordered.len() != self.graph.node_count() {
            let stuck = in_degree.iter().find(|(_, deg)| **deg > 0).map_or_else(
                || "unknown".into(),
                |(idx, _)| self.graph[*idx].as_str().to_string(),
            );
            return Err(CoreError::DependencyCycle { resource: stuck });
        }

        Ok(ordered)
    }
}

/// Progress notifications emitted while [`Engine::apply_with_progress`] executes a [`Plan`].
#[derive(Debug)]
pub enum ApplyEvent<'a> {
    /// About to execute a planned action (`index` is 1-based out of `total`).
    Starting {
        /// 1-based position in the plan.
        index: usize,
        /// Total actions in the plan.
        total: usize,
        /// Planned action starting now.
        action: &'a PlannedAction,
    },
    /// Completed or skipped a planned action.
    Finished {
        /// 1-based position in the plan.
        index: usize,
        /// Total actions in the plan.
        total: usize,
        /// Outcome for this resource.
        result: &'a ResourceResult,
    },
}

/// Core execution engine orchestrating parallel observation, planning, and per-resource apply.
#[derive(Debug, Default)]
pub struct Engine;

impl Engine {
    /// Observe all resources in parallel using scoped threads.
    pub fn observe_all(
        resources: &[Box<dyn Resource>],
        ctx: &Ctx,
    ) -> CoreResult<Vec<ObservedResource>> {
        let results: Vec<CoreResult<ObservedResource>> = std::thread::scope(|scope| {
            let handles: Vec<_> = resources
                .iter()
                .map(|res| scope.spawn(move || res.observe(ctx)))
                .collect();

            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(CoreError::Other("observer thread panicked".into()))
                    })
                })
                .collect()
        });

        let mut observed = Vec::with_capacity(results.len());
        for res in results {
            observed.push(res?);
        }
        observed.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(observed)
    }

    /// Observe all resources, compute differences, and return a topologically ordered [`Plan`].
    pub fn plan(resources: &[Box<dyn Resource>], ctx: &Ctx) -> CoreResult<Plan> {
        let started = Instant::now();
        let observed = Self::observe_all(resources, ctx)?;
        let observed_by_id: BTreeMap<&ResourceId, &ObservedResource> =
            observed.iter().map(|o| (&o.id, o)).collect();

        let mut graph = DependencyGraph::new();
        let mut actions_by_id: BTreeMap<ResourceId, PlannedAction> = BTreeMap::new();

        for res in resources {
            let id = res.id().clone();
            graph.add_node(id.clone());
            for dep in res.dependencies() {
                graph.add_dependency(id.clone(), dep);
            }
            if let Some(obs) = observed_by_id.get(&id)
                && let Some(action) = res.plan(obs, ctx)?
            {
                for dep in &action.dependencies {
                    graph.add_dependency(id.clone(), dep.clone());
                }
                actions_by_id.insert(id, action);
            }
        }

        let ordered_ids = graph.topological_order()?;
        let actions: Vec<PlannedAction> = ordered_ids
            .into_iter()
            .filter_map(|id| actions_by_id.remove(&id))
            .collect();

        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        Ok(Plan {
            actions,
            observed_count: resources.len(),
            observed,
            duration_ms,
        })
    }

    /// Execute a [`Plan`] in dependency order, isolating failures per resource.
    pub fn apply(resources: &[Box<dyn Resource>], plan: &Plan, ctx: &Ctx) -> ApplyReport {
        Self::apply_with_progress(resources, plan, ctx, |_| {})
    }

    /// Execute a [`Plan`] in dependency order, invoking `on_event` before and after each action.
    pub fn apply_with_progress<F>(
        resources: &[Box<dyn Resource>],
        plan: &Plan,
        ctx: &Ctx,
        mut on_event: F,
    ) -> ApplyReport
    where
        F: FnMut(ApplyEvent<'_>),
    {
        let by_id: BTreeMap<&ResourceId, &dyn Resource> =
            resources.iter().map(|r| (r.id(), r.as_ref())).collect();

        let mut report = ApplyReport::default();
        let total = plan.actions.len();

        for (idx, action) in plan.actions.iter().enumerate() {
            let position = idx + 1;
            on_event(ApplyEvent::Starting {
                index: position,
                total,
                action,
            });

            let result = if !action.action.is_executable() {
                ResourceResult::Skipped {
                    id: action.id.clone(),
                    reason: action.summary.clone(),
                }
            } else if let Some(resource) = by_id.get(&action.id) {
                if ctx.dry_run {
                    ResourceResult::Skipped {
                        id: action.id.clone(),
                        reason: format!("dry-run: {}", action.summary),
                    }
                } else {
                    match resource.apply(action, ctx) {
                        Ok(outcome) => ResourceResult::Applied(outcome),
                        Err(err) => ResourceResult::Failed {
                            id: action.id.clone(),
                            error: err.to_string(),
                        },
                    }
                }
            } else {
                ResourceResult::Failed {
                    id: action.id.clone(),
                    error: format!("resource `{}` is not registered in the engine", action.id),
                }
            };

            on_event(ApplyEvent::Finished {
                index: position,
                total,
                result: &result,
            });
            report.results.push(result);
        }

        report
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use proptest::prelude::*;

    use super::*;
    use crate::command::FakeCommandRunner;
    use crate::fs::LocalFs;
    use crate::resource::{ActionKind, ApplyOutcome, ResourceKind};

    struct DummyResource {
        id: ResourceId,
        deps: Vec<ResourceId>,
        installed: Arc<AtomicBool>,
        should_fail: bool,
    }

    impl Resource for DummyResource {
        fn id(&self) -> &ResourceId {
            &self.id
        }

        fn kind(&self) -> ResourceKind {
            ResourceKind::Package
        }

        fn dependencies(&self) -> Vec<ResourceId> {
            self.deps.clone()
        }

        fn observe(&self, _ctx: &Ctx) -> CoreResult<ObservedResource> {
            if self.installed.load(Ordering::SeqCst) {
                let mut obs = ObservedResource::present(self.id.clone(), ResourceKind::Package);
                obs.version = Some("1.0.0".into());
                Ok(obs)
            } else {
                Ok(ObservedResource::missing(
                    self.id.clone(),
                    ResourceKind::Package,
                ))
            }
        }

        fn plan(
            &self,
            observed: &ObservedResource,
            _ctx: &Ctx,
        ) -> CoreResult<Option<PlannedAction>> {
            if observed.exists {
                Ok(None)
            } else {
                Ok(Some(PlannedAction {
                    id: self.id.clone(),
                    kind: ResourceKind::Package,
                    action: ActionKind::Install,
                    summary: "1.0.0".into(),
                    detail: None,
                    remediation: None,
                    destructive: false,
                    needs_sudo: false,
                    dependencies: self.deps.clone(),
                }))
            }
        }

        fn apply(&self, _action: &PlannedAction, _ctx: &Ctx) -> CoreResult<ApplyOutcome> {
            if self.should_fail {
                return Err(CoreError::Other("boom".into()));
            }
            self.installed.store(true, Ordering::SeqCst);
            Ok(ApplyOutcome {
                id: self.id.clone(),
                changed: true,
                version: Some("1.0.0".into()),
                content_hash: None,
                backup_path: None,
                message: "installed".into(),
            })
        }

        fn remove(&self, _ctx: &Ctx) -> CoreResult<()> {
            self.installed.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn engine_plan_apply_replan_is_idempotent_and_isolates_failures() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Ctx::new(
            tmp.path(),
            Arc::new(FakeCommandRunner::new()),
            Arc::new(LocalFs::new(tmp.path())),
        );

        let tc_installed = Arc::new(AtomicBool::new(false));
        let pkg_installed = Arc::new(AtomicBool::new(false));
        let broken_installed = Arc::new(AtomicBool::new(false));

        let resources: Vec<Box<dyn Resource>> = vec![
            Box::new(DummyResource {
                id: ResourceId::new("pkg:cargo:ripgrep"),
                deps: vec![ResourceId::toolchain("rust")],
                installed: Arc::clone(&pkg_installed),
                should_fail: false,
            }),
            Box::new(DummyResource {
                id: ResourceId::toolchain("rust"),
                deps: vec![],
                installed: Arc::clone(&tc_installed),
                should_fail: false,
            }),
            Box::new(DummyResource {
                id: ResourceId::new("pkg:cargo:broken"),
                deps: vec![ResourceId::toolchain("rust")],
                installed: Arc::clone(&broken_installed),
                should_fail: true,
            }),
        ];

        let plan1 = Engine::plan(&resources, &ctx).unwrap();
        assert_eq!(plan1.actions.len(), 3);
        assert_eq!(plan1.actions[0].id.as_str(), "toolchain:rust");

        let report = Engine::apply(&resources, &plan1, &ctx);
        assert_eq!(report.succeeded(), 2);
        assert_eq!(report.failed(), 1);
        assert!(report.has_failures());

        let plan2 = Engine::plan(&resources, &ctx).unwrap();
        assert_eq!(plan2.actions.len(), 1);
        assert_eq!(plan2.actions[0].id.as_str(), "pkg:cargo:broken");
    }

    #[test]
    fn dependency_cycle_is_rejected() {
        let mut graph = DependencyGraph::new();
        graph.add_dependency(ResourceId::new("a"), ResourceId::new("b"));
        graph.add_dependency(ResourceId::new("b"), ResourceId::new("a"));
        assert!(matches!(
            graph.topological_order(),
            Err(CoreError::DependencyCycle { .. })
        ));
    }

    proptest! {
        #[test]
        fn topological_order_respects_all_edges(
            n in 2usize..15,
            edges in prop::collection::vec((0usize..15, 0usize..15), 0..40)
        ) {
            let mut graph = DependencyGraph::new();
            let mut valid_edges = Vec::new();
            for i in 0..n {
                graph.add_node(ResourceId::new(format!("r{i:02}")));
            }
            // Enforce DAG by directing edges from smaller index to larger index.
            for (u, v) in edges {
                let a = u % n;
                let b = v % n;
                if a < b {
                    let dep = ResourceId::new(format!("r{a:02}"));
                    let target = ResourceId::new(format!("r{b:02}"));
                    graph.add_dependency(target.clone(), dep.clone());
                    valid_edges.push((dep, target));
                }
            }

            let order = graph.topological_order().unwrap();
            prop_assert_eq!(order.len(), n);
            let pos: BTreeMap<&ResourceId, usize> =
                order.iter().enumerate().map(|(i, id)| (id, i)).collect();
            for (dep, target) in valid_edges {
                prop_assert!(pos[&dep] < pos[&target]);
            }
        }
    }
}
