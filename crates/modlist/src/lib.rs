//! Compile-time Rust mod trait (`Mod`, `Manifest`, `Registry`) and deterministic
//! DFS post-order dependency resolution (siblings sorted by name).

pub mod builtins;
pub mod js_mods;

use engine::hooks::{EngineHooks, ProcessorHooks};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
pub struct Manifest {
    pub name: &'static str,
    pub version: &'static str,
    pub dependencies: &'static [&'static str],
}

pub trait Mod: Send + Sync {
    fn manifest(&self) -> Manifest;
    fn register(&self, _engine: &mut EngineHooks, _processor: &mut ProcessorHooks) {}
    fn js_game(&self) -> Option<&'static str> {
        None
    }
    fn cli_js(&self) -> Option<&'static str> {
        None
    }
    fn http_route_prefix(&self) -> Option<&'static str> {
        None
    }
    fn handle_http(&self, _req: &backend::http::HttpRequest) -> Option<backend::http::HttpResponse> {
        None
    }
}

#[derive(Default)]
pub struct Registry {
    mods: Vec<Box<dyn Mod>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, m: Box<dyn Mod>) {
        self.mods.push(m);
    }

    /// Resolves mods in ONE deterministic DFS post-order (siblings sorted by name),
    /// rejecting duplicate names, missing dependencies, and dependency cycles.
    pub fn resolve_order(&self) -> Result<Vec<usize>, String> {
        let mut by_name: HashMap<&str, usize> = HashMap::new();
        for (i, m) in self.mods.iter().enumerate() {
            let name = m.manifest().name;
            if by_name.insert(name, i).is_some() {
                return Err(format!("duplicate mod name: {name}"));
            }
        }
        let mut names: Vec<&str> = by_name.keys().copied().collect();
        names.sort_unstable();

        let mut visiting = HashSet::new();
        let mut visited = HashSet::new();
        let mut out = Vec::with_capacity(self.mods.len());

        fn visit<'a>(
            name: &'a str,
            mods: &[Box<dyn Mod>],
            by_name: &HashMap<&'a str, usize>,
            visiting: &mut HashSet<&'a str>,
            visited: &mut HashSet<&'a str>,
            out: &mut Vec<usize>,
        ) -> Result<(), String> {
            if visited.contains(name) {
                return Ok(());
            }
            if !visiting.insert(name) {
                return Err(format!("cyclic mod dependency involving: {name}"));
            }
            let &idx = by_name
                .get(name)
                .ok_or_else(|| format!("missing mod dependency: {name}"))?;
            let mut deps: Vec<&str> = mods[idx].manifest().dependencies.to_vec();
            deps.sort_unstable();
            for dep in deps {
                let Some(&dep_key) = by_name.get_key_value(dep).map(|(k, _)| k) else {
                    return Err(format!("missing mod dependency: {dep} (required by {name})"));
                };
                visit(dep_key, mods, by_name, visiting, visited, out)?;
            }
            visiting.remove(name);
            visited.insert(name);
            out.push(idx);
            Ok(())
        }

        for name in names {
            visit(name, &self.mods, &by_name, &mut visiting, &mut visited, &mut out)?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dummy {
        name: &'static str,
        deps: &'static [&'static str],
    }

    impl Mod for Dummy {
        fn manifest(&self) -> Manifest {
            Manifest {
                name: self.name,
                version: "0.1.0",
                dependencies: self.deps,
            }
        }
    }

    #[test]
    fn resolves_dfs_post_order_and_rejects_cycles() {
        let mut reg = Registry::new();
        reg.add(Box::new(Dummy { name: "b", deps: &["a"] }));
        reg.add(Box::new(Dummy { name: "c", deps: &[] }));
        reg.add(Box::new(Dummy { name: "a", deps: &[] }));
        let order: Vec<&str> = reg
            .resolve_order()
            .unwrap()
            .into_iter()
            .map(|i| reg.mods[i].manifest().name)
            .collect();
        assert_eq!(order, vec!["a", "b", "c"]);

        let mut cyc = Registry::new();
        cyc.add(Box::new(Dummy { name: "x", deps: &["y"] }));
        cyc.add(Box::new(Dummy { name: "y", deps: &["x"] }));
        assert!(cyc.resolve_order().is_err());
    }
}
