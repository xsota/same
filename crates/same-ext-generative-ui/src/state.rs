//! Block-scoped reactive state: declared values plus memoised derived values.

use crate::expr::{self, Budget, Scope};
use anyhow::{anyhow, bail, Result};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_STATE_KEYS: usize = 64;
const MAX_STATE_ARRAY: usize = 200;
const MAX_DERIVED_DEPTH: usize = 16;

pub(crate) fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn scalar(value: &Value) -> bool {
    matches!(value, Value::Bool(_) | Value::Number(_) | Value::String(_))
}

fn allowed(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.len() <= MAX_STATE_ARRAY && items.iter().all(scalar),
        other => scalar(other),
    }
}

fn same_kind(a: &Value, b: &Value) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

#[derive(Debug, Clone, Default)]
pub struct BlockState {
    initial: Map<String, Value>,
    values: Map<String, Value>,
    computed: BTreeMap<String, String>,
    /// Derived value and the state keys it transitively read.
    cache: BTreeMap<String, (Value, BTreeSet<String>)>,
    /// Names of derived values evaluated since the last [`Self::take_recomputed`].
    recomputed: Vec<String>,
}

struct Reader<'a> {
    state: &'a mut BlockState,
    reads: BTreeSet<String>,
    active: Vec<String>,
}

impl Scope for Reader<'_> {
    fn lookup(&mut self, name: &str, budget: &mut Budget) -> Result<Value> {
        if let Some(value) = self.state.values.get(name) {
            self.reads.insert(name.to_owned());
            return Ok(value.clone());
        }
        if let Some((value, reads)) = self.state.cache.get(name) {
            self.reads.extend(reads.iter().cloned());
            return Ok(value.clone());
        }
        let source = self
            .state
            .computed
            .get(name)
            .cloned()
            .ok_or_else(|| anyhow!("unknown name {name:?}"))?;
        if self.active.len() >= MAX_DERIVED_DEPTH || self.active.iter().any(|a| a == name) {
            bail!("derived value {name:?} is cyclic or too deeply chained");
        }
        self.active.push(name.to_owned());
        let outer = std::mem::take(&mut self.reads);
        let result = expr::evaluate(&source, self, budget);
        let reads = std::mem::replace(&mut self.reads, outer);
        self.active.pop();
        let value = result?;
        self.reads.extend(reads.iter().cloned());
        self.state.recomputed.push(name.to_owned());
        self.state
            .cache
            .insert(name.to_owned(), (value.clone(), reads));
        Ok(value)
    }
}

impl BlockState {
    /// `declared` comes from the block; `saved` is persisted and untrusted, so
    /// only declared keys with an unchanged type are restored.
    pub fn new(
        declared: &Map<String, Value>,
        computed: &Map<String, Value>,
        saved: &Map<String, Value>,
    ) -> Self {
        let initial: Map<_, _> = declared
            .iter()
            .filter(|(k, v)| valid_name(k) && allowed(v))
            .take(MAX_STATE_KEYS)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let computed = computed
            .iter()
            .filter(|(k, _)| valid_name(k) && !initial.contains_key(*k))
            .filter_map(|(k, v)| {
                let source = v.as_str().or_else(|| v.get("$expr")?.as_str())?;
                Some((k.clone(), source.to_owned()))
            })
            .take(MAX_STATE_KEYS)
            .collect();
        let mut state = Self {
            values: initial.clone(),
            initial,
            computed,
            ..Self::default()
        };
        for (key, value) in saved {
            let _ = state.set(key, value.clone());
        }
        state
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn values(&self) -> &Map<String, Value> {
        &self.values
    }

    /// Updates a declared key and invalidates only the derived values that read it.
    pub fn set(&mut self, key: &str, value: Value) -> Result<bool> {
        let current = self
            .values
            .get(key)
            .ok_or_else(|| anyhow!("undeclared state key {key:?}"))?;
        if !allowed(&value) || !same_kind(current, &value) {
            bail!("state key {key:?} rejects a value of another type");
        }
        if *current == value {
            return Ok(false);
        }
        let mut next = self.values.clone();
        next.insert(key.to_owned(), value);
        if serde_json::to_vec(&next)?.len() > same_ext_api::MAX_CHAT_INLINE_STATE_BYTES {
            bail!("state exceeds byte limit");
        }
        self.values = next;
        self.cache.retain(|_, (_, reads)| !reads.contains(key));
        Ok(true)
    }

    pub fn reset(&mut self) {
        self.values = self.initial.clone();
        self.cache.clear();
    }

    pub fn evaluate(&mut self, source: &str, budget: &mut Budget) -> Result<Value> {
        let mut reader = Reader {
            state: self,
            reads: BTreeSet::new(),
            active: Vec::new(),
        };
        expr::evaluate(source, &mut reader, budget)
    }

    pub fn take_recomputed(&mut self) -> Vec<String> {
        std::mem::take(&mut self.recomputed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn only_dependents_are_reevaluated_and_saved_state_is_filtered() -> Result<()> {
        let mut state = BlockState::new(
            &map(json!({"a": 1, "b": 2, "obj": {"no": 1}})),
            &map(json!({"da": "a * 2", "db": "b * 2", "total": "da + db", "loop": "loop + 1"})),
            &map(json!({"a": 5, "b": "wrong type", "evil": 1})),
        );
        assert_eq!(state.values(), &map(json!({"a": 5, "b": 2})));
        let mut budget = Budget::default();
        assert_eq!(state.evaluate("total", &mut budget)?, json!(14));
        assert_eq!(state.take_recomputed(), ["da", "db", "total"]);
        assert!(state.set("b", json!(3))?);
        assert_eq!(state.evaluate("total", &mut budget)?, json!(16));
        assert_eq!(state.take_recomputed(), ["db", "total"]);
        assert!(state.evaluate("loop", &mut budget).is_err());
        assert!(state.set("zzz", json!(1)).is_err());
        state.reset();
        assert_eq!(state.get("a"), Some(&json!(1)));
        Ok(())
    }
}
