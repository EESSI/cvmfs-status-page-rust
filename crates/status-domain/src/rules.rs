use anyhow::{anyhow, ensure, Result};
use log::{info, warn};
use rhai::{Engine, AST};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::models::{Status, StatusManager};

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Rule {
    pub id: String,
    pub description: String,
    pub conditions: Vec<Condition>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Condition {
    pub status: Status,
    pub when: String,
}

pub const GROUPS: [&str; 4] = [
    "stratum0_servers",
    "stratum1_servers",
    "sync_servers",
    "eessi_status",
];

pub struct Rules {
    engine: Engine,
    groups: BTreeMap<String, Vec<(Status, AST)>>,
}

impl std::fmt::Debug for Rules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rules")
            .field("groups", &self.groups.keys())
            .finish_non_exhaustive()
    }
}

impl Rules {
    pub fn compile(rules: &[Rule]) -> Result<Self> {
        let mut engine = Engine::new();
        engine
            .set_strict_variables(true)
            .set_max_operations(10_000)
            .set_max_string_size(16_384)
            .set_max_array_size(1_024)
            .set_max_map_size(1_024)
            .disable_symbol("eval");

        let scope = StatusManager::new(&[], None).build_condition_scope();
        let mut groups = BTreeMap::new();
        for rule in rules {
            let id = &rule.id;
            ensure!(!groups.contains_key(id), "duplicate rule group '{id}'");
            ensure!(!rule.conditions.is_empty(), "empty rule group '{id}'");
            let mut conditions = Vec::with_capacity(rule.conditions.len());
            for (index, condition) in rule.conditions.iter().enumerate() {
                let context = || format!("rule '{id}', condition {}", index + 1);
                let ast = engine
                    .compile_expression_with_scope(&scope, &condition.when)
                    .map_err(|e| anyhow!("{}: {e}", context()))?;
                // Check every branch even if an earlier rule would match at runtime.
                engine
                    .eval_ast_with_scope::<bool>(&mut scope.clone(), &ast)
                    .map_err(|e| anyhow!("{} with empty observations: {e}", context()))?;
                conditions.push((condition.status, ast));
            }
            groups.insert(id.clone(), conditions);
        }
        for id in GROUPS {
            ensure!(groups.contains_key(id), "missing rule group '{id}'");
        }
        Ok(Self { engine, groups })
    }

    pub fn evaluate(&self, manager: &StatusManager) -> crate::Health {
        let scope = manager.build_condition_scope();
        let evaluate = |id: &str| {
            let mut scope = scope.clone();
            for (index, (status, ast)) in self.groups[id].iter().enumerate() {
                match self.engine.eval_ast_with_scope::<bool>(&mut scope, ast) {
                    Ok(true) => {
                        info!("{id} status: {status}");
                        return *status;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        warn!("rule '{id}', condition {} failed: {e}", index + 1);
                        return Status::FAILED;
                    }
                }
            }
            Status::FAILED
        };
        crate::Health {
            overall: evaluate("eessi_status"),
            stratum0: evaluate("stratum0_servers"),
            stratum1: evaluate("stratum1_servers"),
            syncservers: evaluate("sync_servers"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Deserialize)]
    struct ConfigFile {
        rules: Vec<Rule>,
    }

    #[test]
    fn checks_all_groups_and_all_conditions_before_scraping() {
        let mut config: ConfigFile =
            serde_json::from_str(include_str!("../../../config.json")).unwrap();
        let mut rules = config.rules.clone();
        rules.push(rules[0].clone());
        assert!(Rules::compile(&rules).is_err());
        assert!(Rules::compile(&rules[1..4]).is_err());
        rules[0].conditions.clear();
        assert!(Rules::compile(&rules).is_err());
        for invalid in [
            "(",
            "0",
            "unknown_name",
            "true || unknown_name > 0",
            "1 / 0 == 1",
        ] {
            config.rules[0].conditions[1].when = invalid.to_owned();
            let err = Rules::compile(&config.rules).expect_err(invalid);
            assert!(err.to_string().contains(&config.rules[0].id), "{err}");
        }
    }
}
