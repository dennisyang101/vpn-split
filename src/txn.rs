//! Route transactions: journal before every mutation, roll back the whole batch on failure,
//! and never touch a route that doesn't match this tunnel's exact gateway/interface.

use crate::config::{self, Paths};
use crate::entry::{canonical, is_route_target, valid_cidr, valid_ip, valid_wildcard};
use crate::journal::{self, State};
use crate::routes::{exact, exact_route, route_table, tunnel_live, Hop, Route, HALVES};
use crate::sys::Sys;
use std::collections::BTreeSet;
use std::net::Ipv4Addr;

fn route_add(sys: &dyn Sys, dest: &str, gw: &str) -> bool {
    sys.succeeds("route", &["-n", "add", "-net", dest, gw])
}

fn route_delete(sys: &dyn Sys, dest: &str, gw: &str) -> bool {
    sys.succeeds("route", &["-n", "delete", "-net", dest, gw])
}

/// True only when `dest` has exactly one route and it is via `hop`.
fn routed_via(sys: &dyn Sys, dest: &str, hop: &Hop) -> Result<bool, ()> {
    exact_route(sys, dest)
        .map(|r| r == [hop.clone()])
        .map_err(|_| ())
}

fn describe(hops: &[Hop]) -> String {
    let s: Vec<String> = hops
        .iter()
        .map(|h| format!("{} {}", h.gw, h.iface))
        .collect();
    if s.is_empty() {
        "無".into()
    } else {
        s.join(" ")
    }
}

pub fn resolve(sys: &dyn Sys, host: &str) -> Vec<String> {
    let out = sys
        .output("dscacheutil", &["-q", "host", "-a", "name", host])
        .unwrap_or_default();
    out.lines()
        .filter_map(|l| l.strip_prefix("ip_address:").map(str::trim))
        .filter(|ip| valid_ip(ip))
        .map(str::to_string)
        .collect()
}

/// Canonical CIDRs for listed IPs, CIDRs and resolved domains; wildcards contribute via learned IPs only.
pub fn build_targets(sys: &dyn Sys, entries: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for host in entries {
        if valid_wildcard(host) {
            continue;
        }
        if is_route_target(host) {
            out.extend(canonical(host));
            continue;
        }
        let ips = resolve(sys, host);
        if ips.is_empty() {
            return Err(format!("網域解析失敗：{host}，保留 VPN 原路由"));
        }
        out.extend(ips.iter().filter_map(|ip| canonical(ip)));
    }
    Ok(out)
}

/// Learned IPs are best-effort: one already routed elsewhere (e.g. the VPN endpoint) is skipped.
fn drop_conflicts(table: &[Route], learned: &[String], hop: &Hop) -> Vec<String> {
    learned
        .iter()
        .filter(|t| {
            !table
                .iter()
                .any(|r| &r.dest == *t && r.dest.ends_with("/32") && r.hop != *hop)
        })
        .cloned()
        .collect()
}

fn cidr_range(cidr: &str) -> Option<(u32, u32, u32)> {
    let (ip, prefix) = cidr.split_once('/')?;
    let prefix: u32 = prefix.parse().ok()?;
    let n = u32::from(ip.parse::<Ipv4Addr>().ok()?);
    let size = 1u64 << (32 - prefix);
    let base = (u64::from(n) / size) * size;
    Some((prefix, base as u32, (base + size - 1) as u32))
}

/// Any route inside `target` (same or longer prefix) via a different hop.
fn has_foreign_route(table: &[Route], target: &str, hop: &Hop) -> bool {
    let Some((t_prefix, lo, hi)) = cidr_range(target) else {
        return true;
    };
    table.iter().any(|r| {
        cidr_range(&r.dest)
            .is_some_and(|(prefix, start, _)| prefix >= t_prefix && (lo..=hi).contains(&start))
            && r.hop != *hop
    })
}

/// Never overwrite pre-existing routes, even ones that happen to use the VPN.
fn check_targets(sys: &dyn Sys, hop: &Hop, targets: &[String]) -> Result<(), String> {
    for t in targets {
        let table = route_table(sys).map_err(|_| format!("目標包含其他路由：{t}"))?;
        if has_foreign_route(&table, t, hop) {
            return Err(format!("目標包含其他路由：{t}"));
        }
        let actual = exact(&table, t);
        if !actual.is_empty() && actual != [hop.clone()] {
            return Err(format!("路由衝突：{t}"));
        }
    }
    Ok(())
}

fn journal(p: &Paths, key: &str, value: &str) -> Result<(), String> {
    journal::append(&p.state, key, value).map_err(|e| format!("無法寫入路由狀態：{e}"))
}

/// Callers roll back with `restore_routes` when this fails.
fn add_targets(sys: &dyn Sys, p: &Paths, hop: &Hop, targets: &[String]) -> Result<(), String> {
    for t in targets {
        journal(p, "desired", t)?;
        if !exact_route(sys, t).is_ok_and(|r| r.is_empty()) {
            continue;
        }
        journal(p, "owned", t)?;
        if !route_add(sys, t, &hop.gw) {
            return Err(format!("新增路由失敗：{t}"));
        }
        let actual = exact_route(sys, t).unwrap_or_default();
        if actual != [hop.clone()] {
            // The kernel can bind the gateway to another interface while the tunnel flaps; restore would skip that route.
            if actual.iter().any(|h| h.gw == hop.gw) {
                route_delete(sys, t, &hop.gw);
            }
            return Err(format!("新增路由失敗：{t} 走 {}", describe(&actual)));
        }
    }
    Ok(())
}

fn restore_halves(sys: &dyn Sys, state: &State, hop: &Hop, live: bool) -> Result<(), String> {
    let mut failed = None;
    for half in HALVES {
        if !state.has("removed", half) {
            continue;
        }
        match exact_route(sys, half) {
            Ok(actual) if actual.is_empty() => {
                if live
                    && !(route_add(sys, half, &hop.gw) && routed_via(sys, half, hop) == Ok(true))
                {
                    failed.get_or_insert_with(|| "路由尚未完全復原，狀態已保留".to_string());
                }
            }
            Ok(actual) if actual == [hop.clone()] => {}
            _ => {
                eprintln!("vpn-split: 復原衝突：{half} 已由其他路由接管");
                failed.get_or_insert_with(|| format!("復原衝突：{half} 已由其他路由接管"));
            }
        }
    }
    failed.map_or(Ok(()), Err)
}

fn remove_owned(sys: &dyn Sys, state: &State, hop: &Hop) -> bool {
    let mut ok = true;
    for t in state.values("owned") {
        if !valid_cidr(t) {
            ok = false;
            continue;
        }
        match routed_via(sys, t, hop) {
            Err(()) => ok = false,
            Ok(false) => {}
            Ok(true) => {
                if !route_delete(sys, t, &hop.gw) || routed_via(sys, t, hop) != Ok(false) {
                    ok = false;
                }
            }
        }
    }
    ok
}

/// Undoes the journaled transaction. The /1 halves come back before host routes go,
/// so rollback never opens a gap where traffic leaves outside the VPN.
pub fn restore_routes(sys: &dyn Sys, p: &Paths) -> Result<(), String> {
    let Some(state) = journal::read(&p.state)? else {
        return Ok(());
    };
    let hop = state.hop().ok_or("無效的路由狀態，保留供人工檢查")?;
    let live = tunnel_live(sys, &hop);
    restore_halves(sys, &state, &hop, live)?;
    if !remove_owned(sys, &state, &hop) {
        return Err("路由尚未完全復原，狀態已保留".into());
    }
    let content = format!("gw={}\niface={}\napplied=full\n", hop.gw, hop.iface);
    journal::replace(&p.state, "restored", &content).map_err(|e| format!("無法寫入路由狀態：{e}"))
}

fn rollback(sys: &dyn Sys, p: &Paths, err: String) -> String {
    if let Err(e) = restore_routes(sys, p) {
        eprintln!("vpn-split: {e}");
    }
    err
}

fn direct_default_ok(sys: &dyn Sys) -> bool {
    matches!(exact_route(sys, "0.0.0.0/0").as_deref(), Ok([h]) if !h.gw.is_empty() && !h.iface.starts_with("utun"))
}

fn targets_intact(sys: &dyn Sys, hop: &Hop, targets: &BTreeSet<String>) -> bool {
    let Ok(table) = route_table(sys) else {
        return false;
    };
    targets.iter().all(|t| exact(&table, t) == [hop.clone()])
        && HALVES.iter().all(|h| exact(&table, h).is_empty())
}

fn plan_targets(
    sys: &dyn Sys,
    p: &Paths,
    hop: &Hop,
    learned: &[String],
) -> Result<BTreeSet<String>, String> {
    let entries = config::entries(p)?;
    if !direct_default_ok(sys) {
        return Err("缺少單一非 VPN 的原始 default 路由，拒絕分流".into());
    }
    let mut targets: BTreeSet<String> = build_targets(sys, &entries)?.into_iter().collect();
    let table = route_table(sys).map_err(|_| "無法讀取路由表".to_string())?;
    targets.extend(drop_conflicts(&table, learned, hop));
    Ok(targets)
}

/// Routes each target via the tunnel, then removes the tunnel's /1 defaults. `learned` are canonical /32s.
pub fn apply_split(sys: &dyn Sys, p: &Paths, hop: &Hop, learned: &[String]) -> Result<(), String> {
    let targets = plan_targets(sys, p, hop, learned)?;
    let mut state = journal::read(&p.state)?;
    if state
        .as_ref()
        .is_some_and(|s| s.get("applied") == Some("pending"))
    {
        restore_routes(sys, p)?;
        state = journal::read(&p.state)?;
    }
    if targets
        .iter()
        .any(|t| t == "0.0.0.0/0" || HALVES.contains(&t.as_str()))
    {
        return Err("清單不可包含預設路由 /0 或 VPN 的原始 /1 路由".into());
    }
    if let Some(s) = &state {
        if s.get("gw") != Some(&hop.gw) || s.get("iface") != Some(&hop.iface) {
            restore_routes(sys, p)?;
            let _ = std::fs::remove_file(&p.state);
            state = None;
        }
    }
    if let Some(s) = state.filter(|s| s.get("applied") == Some("split")) {
        let old: BTreeSet<String> = s
            .values("desired")
            .into_iter()
            .map(str::to_string)
            .collect();
        // Pure additions (e.g. learned wildcard IPs) extend the applied split without a rebuild.
        if old.is_subset(&targets) && targets_intact(sys, hop, &old) {
            let added: Vec<String> = targets.difference(&old).cloned().collect();
            if added.is_empty() {
                return Ok(());
            }
            check_targets(sys, hop, &added)?;
            return add_targets(sys, p, hop, &added).map_err(|e| rollback(sys, p, e));
        }
        restore_routes(sys, p)?;
    }
    let targets: Vec<String> = targets.into_iter().collect();
    fresh_split(sys, p, hop, &targets)
}

fn fresh_split(sys: &dyn Sys, p: &Paths, hop: &Hop, targets: &[String]) -> Result<(), String> {
    check_targets(sys, hop, targets)?;
    for half in HALVES {
        if routed_via(sys, half, hop) != Ok(true) {
            return Err("需要同一 VPN 的兩條互補 /1 路由".into());
        }
    }
    let pending = format!("gw={}\niface={}\napplied=pending\n", hop.gw, hop.iface);
    journal::replace(&p.state, "new", &pending).map_err(|e| format!("無法寫入路由狀態：{e}"))?;
    add_targets(sys, p, hop, targets).map_err(|e| rollback(sys, p, e))?;
    for half in HALVES {
        journal(p, "removed", half).map_err(|e| rollback(sys, p, e))?;
        if !route_delete(sys, half, &hop.gw) || !exact_route(sys, half).is_ok_and(|r| r.is_empty())
        {
            return Err(rollback(sys, p, format!("移除 VPN 預設路由失敗：{half}")));
        }
    }
    mark_applied(p).map_err(|e| rollback(sys, p, e))
}

fn mark_applied(p: &Paths) -> Result<(), String> {
    let text = std::fs::read_to_string(&p.state).map_err(|e| e.to_string())?;
    let mut kept: String = text
        .lines()
        .filter(|l| !l.starts_with("applied="))
        .map(|l| format!("{l}\n"))
        .collect();
    kept.push_str("applied=split\n");
    journal::replace(&p.state, "applied", &kept).map_err(|e| format!("無法寫入路由狀態：{e}"))
}

#[cfg(test)]
#[path = "txn_tests.rs"]
mod tests;
