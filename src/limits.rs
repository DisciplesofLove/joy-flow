//! Limits a host can put on this Joy Flow, for example a free plan on a
//! shared machine. None are set by default; each comes from the environment:
//!
//! - `JOYFLOW_MAX_WORKFLOWS`: most workflows that may be saved.
//! - `JOYFLOW_MAX_ACTIVE`: most workflows that may be switched on.
//! - `JOYFLOW_TRIGGERS_OFF`: start steps (comma list, like
//!   `trigger.watch,trigger.email`) a switched-on workflow may not use.
//!   They still run by hand.
//!
//! Saving is refused past a limit, and switching on past one. A workflow
//! already on can always be saved and switched off. Workflows switched on
//! before a limit came in are held to it too: only the allowed ones listen
//! (see [`Limits::live`]). The check and the write are one step within a
//! process; separate `joyflow` commands on the same folder are not locked
//! against each other.
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Limits {
    pub max_workflows: Option<usize>,
    pub max_active: Option<usize>,
    pub triggers_off: Vec<String>,
}

fn number(name: &str) -> Option<usize> {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok())
}

impl Limits {
    /// No limit is set (the default), so nothing needs checking.
    pub fn is_none(&self) -> bool {
        self.max_workflows.is_none() && self.max_active.is_none() && self.triggers_off.is_empty()
    }

    pub fn from_env() -> Limits {
        let triggers_off = std::env::var("JOYFLOW_TRIGGERS_OFF").unwrap_or_default().split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
        Limits { max_workflows: number("JOYFLOW_MAX_WORKFLOWS"), max_active: number("JOYFLOW_MAX_ACTIVE"), triggers_off }
    }

    /// A start step of `w` that may not listen here, if there is one.
    fn blocked_trigger<'a>(&self, w: &'a Value) -> Option<&'a str> {
        w["nodes"].as_array()?.iter().filter(|n| n["disabled"] != true).filter_map(|n| n["type"].as_str()).find(|t| self.triggers_off.iter().any(|off| off == t))
    }

    /// Whether `w` may be saved as it is, next to the workflows saved now
    /// (`all`, which may hold an older copy of `w`).
    pub fn check(&self, all: &[Value], w: &Value) -> Result<(), String> {
        let id = w["id"].as_str().unwrap_or("");
        let others = || all.iter().filter(|o| o["id"].as_str().unwrap_or("") != id || id.is_empty());
        let is_new = id.is_empty() || all.iter().all(|o| o["id"].as_str() != Some(id));
        if let Some(max) = self.max_workflows {
            if is_new && others().count() >= max {
                return Err(format!("This plan keeps up to {max} workflows. Delete one to save another."));
            }
        }
        // Only switching on is checked: one already on can always be saved
        // (and switched off), and [`Limits::live`] holds it to the limits.
        let was_on = all.iter().any(|o| !id.is_empty() && o["id"].as_str() == Some(id) && o["active"] == true);
        if w["active"] == true && !was_on {
            if let Some(t) = self.blocked_trigger(w) {
                let label = crate::nodes::kind(t).map(|k| k.label.to_string()).unwrap_or_else(|| t.to_string());
                return Err(format!("On this plan a workflow that starts \"{label}\" can't be switched on. You can still run it by hand."));
            }
            if let Some(max) = self.max_active {
                if others().filter(|o| o["active"] == true).count() >= max {
                    return Err(format!("This plan has up to {max} workflows switched on at once. Switch one off first."));
                }
            }
        }
        Ok(())
    }

    /// Of the switched-on workflows, the ones that may listen: none with a
    /// start step that is off here, and at most the allowed number (oldest
    /// first, so the same ones keep running).
    pub fn live(&self, active: Vec<Value>) -> Vec<Value> {
        let mut ok: Vec<Value> = active.into_iter().filter(|w| self.blocked_trigger(w).is_none()).collect();
        if let Some(max) = self.max_active {
            if ok.len() > max {
                ok.sort_by(|a, b| a["created"].as_str().unwrap_or("").cmp(b["created"].as_str().unwrap_or("")).then_with(|| a["id"].as_str().cmp(&b["id"].as_str())));
                ok.truncate(max);
            }
        }
        ok
    }
}

/// The switched-on workflows that may listen under this run's limits.
pub fn live_workflows() -> Vec<Value> {
    Limits::from_env().live(crate::store::workflows().into_iter().filter(|w| w["active"] == true).map(crate::store::live_copy).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn w(id: &str, active: bool, trigger: &str) -> Value {
        json!({"id": id, "name": id, "active": active, "created": format!("2026-01-0{}", id.trim_start_matches('w')), "nodes": [{"id": "s", "type": trigger}], "edges": []})
    }

    #[test]
    fn no_limits_by_default() {
        let l = Limits::default();
        let all: Vec<Value> = (1..=9).map(|i| w(&format!("w{i}"), true, "trigger.watch")).collect();
        assert!(l.check(&all, &w("w0", true, "trigger.watch")).is_ok());
        assert_eq!(l.live(all.clone()).len(), 9);
    }

    #[test]
    fn saving_and_switching_on_are_held_to_the_limits() {
        let l = Limits { max_workflows: Some(3), max_active: Some(2), triggers_off: vec!["trigger.watch".into(), "trigger.email".into()] };
        let all = vec![w("w1", true, "trigger.webhook"), w("w2", false, "trigger.manual"), w("w3", false, "trigger.schedule")];
        // A fourth is refused; changing one already saved is fine.
        assert!(l.check(&all, &w("w4", false, "trigger.manual")).unwrap_err().contains("up to 3 workflows"));
        assert!(l.check(&all, &json!({"name": "no id", "nodes": []})).is_err());
        assert!(l.check(&all, &w("w2", false, "trigger.form")).is_ok());
        // A second switched on is fine, a third is not.
        assert!(l.check(&all, &w("w2", true, "trigger.manual")).is_ok());
        let two_on = vec![w("w1", true, "trigger.webhook"), w("w2", true, "trigger.manual"), w("w3", false, "trigger.schedule")];
        assert!(l.check(&two_on, &w("w3", true, "trigger.schedule")).unwrap_err().contains("up to 2"));
        // Saving one that is already on again is fine, even past the limits
        // (so the editor can always save and switch it off).
        assert!(l.check(&two_on, &w("w1", true, "trigger.webhook")).is_ok());
        let three_on = vec![w("w1", true, "trigger.watch"), w("w2", true, "trigger.manual"), w("w3", true, "trigger.schedule")];
        assert!(l.check(&three_on, &w("w1", true, "trigger.watch")).is_ok());
        assert!(l.check(&three_on, &w("w1", false, "trigger.watch")).is_ok());
        // A start step that is off here can't be switched on, but can be saved off.
        assert!(l.check(&all, &w("w2", true, "trigger.watch")).unwrap_err().contains("run it by hand"));
        assert!(l.check(&all, &w("w2", false, "trigger.watch")).is_ok());
    }

    #[test]
    fn workflows_already_on_are_held_to_the_limits_too() {
        let l = Limits { max_workflows: None, max_active: Some(2), triggers_off: vec!["trigger.email".into()] };
        let on = vec![w("w3", true, "trigger.webhook"), w("w1", true, "trigger.email"), w("w2", true, "trigger.schedule"), w("w4", true, "trigger.form")];
        let live: Vec<String> = l.live(on).iter().map(|w| w["id"].as_str().unwrap().to_string()).collect();
        assert_eq!(live, vec!["w2", "w3"]);
    }
}
