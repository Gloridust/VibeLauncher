//! Manager-only ordering. Profile configuration, routing and launch order never change.
use serde::{Deserialize, Serialize};
use std::path::Path;
use vl_core::paths::write_atomic;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Layout {
    pub groups: Vec<Group>,
    ungrouped: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    ids: Vec<String>,
}

impl Layout {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        write_atomic(path, &serde_json::to_vec_pretty(self)?)
    }

    pub fn edit(&mut self, old: &str, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.groups.iter().any(|g| g.name != old && g.name.to_lowercase() == name.to_lowercase()) {
            return false;
        }
        if old.is_empty() {
            self.groups.push(Group { name: name.into(), ids: vec![] });
        } else if let Some(g) = self.groups.iter_mut().find(|g| g.name == old) {
            g.name = name.into();
        } else {
            return false;
        }
        true
    }

    pub fn remove(&mut self, name: &str) {
        self.groups.retain(|g| g.name != name);
    }

    pub fn group(&self, id: &str) -> &str {
        self.groups.iter().find(|g| g.ids.iter().any(|x| x == id)).map_or("", |g| &g.name)
    }

    fn order(&self, name: &str) -> &Vec<String> {
        self.groups.iter().find(|g| g.name == name).map_or(&self.ungrouped, |g| &g.ids)
    }

    pub fn position(&self, name: &str, id: &str) -> usize {
        self.order(name).iter().position(|x| x == id).unwrap_or(usize::MAX)
    }

    pub fn retain(&mut self, exists: impl Fn(&str) -> bool) {
        for g in &mut self.groups {
            g.ids.retain(|x| exists(x));
        }
        self.ungrouped.retain(|x| exists(x));
    }

    pub fn place(&mut self, id: &str, name: &str, anchor: &str, after: bool, visible: &[String]) {
        if id == anchor || (!name.is_empty() && !self.groups.iter().any(|g| g.name == name)) {
            return;
        }
        for x in visible {
            if self.group(x).is_empty() && !self.ungrouped.contains(x) {
                self.ungrouped.push(x.clone());
            }
        }
        self.retain(|x| x != id);
        let ids = self.groups.iter_mut().find(|g| g.name == name).map_or(&mut self.ungrouped, |g| &mut g.ids);
        let index = ids.iter().position(|x| x == anchor).map_or(ids.len(), |i| i + usize::from(after));
        ids.insert(index, id.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouping_and_order_survive_reopen_without_changing_profiles() {
        let mut l = Layout::default();
        let profiles = ["a".into(), "b".into(), "c".into()];
        assert!(l.edit("", "Team"));
        assert!(!l.edit("", " team "));
        assert!(!l.edit("", "  "));
        l.place("b", "Team", "", false, &profiles);
        l.place("c", "Team", "b", false, &profiles);
        assert!(l.edit("Team", "Work"));
        let file = std::env::temp_dir().join(format!("vl-layout-{}.json", std::process::id()));
        l.save(&file).unwrap();
        let mut l = Layout::load(&file).unwrap();
        std::fs::remove_file(file).unwrap();
        assert_eq!(l.order("Work"), &["c", "b"]);
        l.place("b", "", "a", false, &profiles);
        assert_eq!(l.order(""), &["b", "a"]);
        assert_eq!(l.group("c"), "Work");
        l.remove("Work");
        assert_eq!(l.group("c"), "");
        assert_eq!(profiles, ["a", "b", "c"]);
    }
}
