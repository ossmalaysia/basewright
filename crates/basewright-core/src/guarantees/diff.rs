//! Compare per-role capabilities for change review.
use super::{
    actions_for, actor, channel_actor, entries, move_name, transitions, Action, Dependencies, Permissions, Routes,
    VIAS,
};
use crate::access;
use crate::auth::Via;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAX_CHECKS: u128 = 200_000;

type Conditions = BTreeSet<BTreeSet<String>>;
type Snapshot<'a> = BTreeMap<(&'a str, usize, Action<'a>), Conditions>;

fn conditions(routes: Routes) -> Conditions {
    let mut all: Conditions = routes.into_values().flatten().map(|p| p.conditions).collect();
    if all.contains(&BTreeSet::new()) {
        return BTreeSet::from([BTreeSet::new()]);
    }
    let ordered = all.clone();
    all.retain(|c| !ordered.iter().any(|other| other.len() < c.len() && other.is_subset(c)));
    all
}

fn snapshot_actions(contract: &Value) -> impl Iterator<Item = Action<'_>> {
    entries(&contract["entities"]).flat_map(|(entity, def)| {
        access::ACTIONS
            .into_iter()
            .map(|verb| Action::Do(entity, verb))
            .chain(entries(&def["fields"]).flat_map(|(field, _)| {
                [Action::Write(entity, field), Action::See(entity, field)]
            }))
            .chain(entries(&def["computed"]).map(|(field, _)| Action::See(entity, field)))
            .chain(
                transitions(def)
                    .iter()
                    .filter_map(|mv| move_name(mv).map(|name| Action::Move(entity, name))),
            )
    })
}

fn snapshot_checks(contract: &Value) -> u128 {
    let roles = entries(&contract["roles"]).count() as u128;
    roles * VIAS.len() as u128 * snapshot_actions(contract).count() as u128
}

fn snapshot(contract: &Value) -> Snapshot<'_> {
    let mut out = Snapshot::new();
    let graph = Dependencies::new();
    access::with_shared_memo(contract, || {
        for (role, _) in entries(&contract["roles"]) {
            for (via_ix, via) in VIAS.into_iter().enumerate() {
                let roles = std::slice::from_ref(role);
                let actor = if access::external_role(contract, role) {
                    if via != Via::Mcp {
                        continue;
                    }
                    channel_actor(roles)
                } else {
                    actor(roles, via)
                };
                let p = Permissions::new(contract, &actor, false);
                for action in snapshot_actions(contract) {
                    let grants = conditions(actions_for(&p, action, &graph, false));
                    if !grants.is_empty() {
                        out.insert((role, via_ix, action), grants);
                    }
                }
            }
        }
    });
    out
}

fn when(conditions: &Conditions) -> String {
    if conditions.contains(&BTreeSet::new()) {
        return String::new();
    }
    let text = conditions
        .iter()
        .map(|or| or.iter().cloned().collect::<Vec<_>>().join(" and "))
        .collect::<Vec<_>>()
        .join(" or ");
    format!(" (only when {text})")
}

fn added(before: &Conditions, after: &Conditions) -> Conditions {
    after.iter().filter(|a| !before.iter().any(|b| b.is_subset(a))).cloned().collect()
}

pub(crate) struct AccessChange {
    pub text: String,
    pub widens: bool,
}

pub(crate) fn access_changes(old: &Value, new: &Value) -> Vec<AccessChange> {
    if old == new || (old["roles"] == new["roles"] && old["entities"] == new["entities"]) {
        return vec![];
    }
    let checks = snapshot_checks(old).max(snapshot_checks(new));
    if checks > MAX_CHECKS {
        return vec![AccessChange {
            text: format!(
                "Access changes not listed: this contract is too large to compare role by role \
                 ({checks} checks; at most {MAX_CHECKS}). Use check_access to review roles."
            ),
            widens: true,
        }];
    }
    let old = snapshot(old);
    let new = snapshot(new);
    let keys: BTreeSet<_> = old.keys().chain(new.keys()).copied().collect();
    let empty = Conditions::new();
    let mut grouped = BTreeMap::<_, BTreeSet<usize>>::new();
    for (role, via, action) in keys {
        let key = (role, via, action);
        let before = old.get(&key).unwrap_or(&empty);
        let after = new.get(&key).unwrap_or(&empty);
        for (widens, change) in [(true, added(before, after)), (false, added(after, before))] {
            if change.is_empty() {
                continue;
            }
            let direction = if widens { "can now" } else { "can no longer" };
            let text = format!("{direction} {}{}", action.text(), when(&change));
            grouped
                .entry((
                    !widens,
                    !role.split('_').any(|part| matches!(part, "agent" | "bot" | "ai")),
                    role,
                    text,
                ))
                .or_default()
                .insert(via);
        }
    }
    let mut lines: Vec<_> = grouped
        .into_iter()
        .map(|((narrows, person, role, text), vias)| {
            let first = *vias.first().unwrap_or(&0);
            let suffix = if vias.len() == VIAS.len() {
                String::new()
            } else {
                format!(
                    " (via {})",
                    vias.into_iter().map(|i| VIAS[i].as_str()).collect::<Vec<_>>().join(", ")
                )
            };
            (
                (narrows, person, first, role),
                AccessChange { text: format!("{role}{suffix} {text}"), widens: !narrows },
            )
        })
        .collect();
    lines.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.text.cmp(&b.1.text)));
    lines.into_iter().map(|(_, line)| line).collect()
}

/// The per-role differences in contract access, in review order.
pub fn access_diff(old: &Value, new: &Value) -> Vec<String> {
    access_changes(old, new).into_iter().map(|change| change.text).collect()
}
