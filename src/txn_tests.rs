use super::*;
use crate::config::Paths;
use crate::journal;
use crate::routes::{exact, Hop};
use crate::sys::fake::FakeSys;
use std::fs;

const UTUN7: &str = "utun7: flags=8051<UP,POINTOPOINT,RUNNING>\n    inet 10.8.0.2 --> 10.8.0.1 netmask 0xffffffff\n";
const BASE_TABLE: &str = "Destination Gateway Flags Netif\ndefault 192.0.2.1 UGScg en0\n0/1 10.8.0.1 UGSc utun7\n128.0/1 10.8.0.1 UGSc utun7\n";

struct Fx {
    _dir: tempfile::TempDir,
    p: Paths,
    sys: FakeSys,
    hop: Hop,
}

fn fx(hosts: &str) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let p = Paths::new(base.join("conf"), base.join("run"), false, None);
    fs::create_dir_all(&p.conf_dir).unwrap();
    fs::create_dir_all(&p.run_dir).unwrap();
    fs::write(&p.hosts, hosts).unwrap();
    let sys = FakeSys::new();
    sys.set_table(BASE_TABLE);
    sys.set_ifconfig(UTUN7);
    sys.set_dns("a.example", &["203.0.113.20"]);
    let hop = Hop {
        gw: "10.8.0.1".into(),
        iface: "utun7".into(),
    };
    Fx {
        _dir: dir,
        p,
        sys,
        hop,
    }
}

impl Fx {
    fn apply(&self) -> Result<(), String> {
        apply_split(&self.sys, &self.p, &self.hop, &[])
    }
    fn apply_learned(&self, learned: &[&str]) -> Result<(), String> {
        let learned: Vec<String> = learned.iter().map(|s| s.to_string()).collect();
        apply_split(&self.sys, &self.p, &self.hop, &learned)
    }
    fn route(&self, dest: &str) -> Vec<Hop> {
        exact(&self.sys.table.lock().unwrap(), dest)
    }
    fn via_vpn(&self, dest: &str) -> bool {
        self.route(dest) == [self.hop.clone()]
    }
    fn halves_intact(&self) -> bool {
        self.via_vpn("0.0.0.0/1") && self.via_vpn("128.0.0.0/1")
    }
    fn applied(&self) -> Option<String> {
        journal::read(&self.p.state)
            .unwrap()
            .and_then(|s| s.get("applied").map(str::to_string))
    }
    fn add_route(&self, line: &str) {
        let mut table = self.sys.table.lock().unwrap();
        table.extend(crate::routes::parse_table(line));
    }
}

#[test]
fn split_installs_targets_then_removes_both_halves() {
    let f = fx("a.example\n192.0.2.0/24\n");
    f.apply().unwrap();
    assert!(f.via_vpn("203.0.113.20/32") && f.via_vpn("192.0.2.0/24"));
    assert!(f.route("0.0.0.0/1").is_empty() && f.route("128.0.0.0/1").is_empty());
    let state = fs::read_to_string(&f.p.state).unwrap();
    assert!(state.starts_with("gw=10.8.0.1\niface=utun7\n"));
    assert!(state.contains("owned=192.0.2.0/24\n") && state.contains("removed=128.0.0.0/1\n"));
    assert_eq!(f.applied().as_deref(), Some("split"));
}

#[test]
fn second_apply_is_noop_and_restore_returns_to_full() {
    let f = fx("192.0.2.0/24\n");
    f.apply().unwrap();
    let before = f.sys.mutations().len();
    f.apply().unwrap();
    assert_eq!(f.sys.mutations().len(), before);
    restore_routes(&f.sys, &f.p).unwrap();
    assert!(f.halves_intact() && f.route("192.0.2.0/24").is_empty());
    assert_eq!(f.applied().as_deref(), Some("full"));
}

#[test]
fn conflicting_route_is_never_overwritten() {
    let f = fx("192.0.2.0/24\n");
    f.add_route("192.0.2.0/24 192.0.2.254 UGSc en0\n");
    assert_eq!(f.apply().unwrap_err(), "目標包含其他路由：192.0.2.0/24");
    assert!(f.sys.mutations().is_empty());
}

#[test]
fn more_specific_third_party_route_blocks_split() {
    let f = fx("192.0.2.0/24\n");
    f.add_route("192.0.2.128/25 192.0.2.254 UGSc en0\n");
    assert_eq!(f.apply().unwrap_err(), "目標包含其他路由：192.0.2.0/24");
}

#[test]
fn matching_preexisting_route_is_used_but_not_owned() {
    let f = fx("192.0.2.0/24\n");
    f.add_route("192.0.2.0/24 10.8.0.1 UGSc utun7\n");
    f.apply().unwrap();
    restore_routes(&f.sys, &f.p).unwrap();
    assert!(
        f.via_vpn("192.0.2.0/24"),
        "route we didn't add must survive restore"
    );
}

#[test]
fn add_failure_rolls_back() {
    let f = fx("192.0.2.0/24\n198.51.100.0/24\n");
    f.sys
        .fail_add
        .lock()
        .unwrap()
        .insert("198.51.100.0/24".into());
    assert_eq!(f.apply().unwrap_err(), "新增路由失敗：198.51.100.0/24");
    assert!(f.halves_intact() && f.route("192.0.2.0/24").is_empty());
    assert_eq!(f.applied().as_deref(), Some("full"));
}

#[test]
fn delete_half_failure_rolls_back() {
    let f = fx("192.0.2.0/24\n");
    f.sys
        .fail_delete
        .lock()
        .unwrap()
        .insert("128.0.0.0/1".into());
    assert_eq!(f.apply().unwrap_err(), "移除 VPN 預設路由失敗：128.0.0.0/1");
    assert!(f.halves_intact() && f.route("192.0.2.0/24").is_empty());
}

#[test]
fn journal_write_failure_rolls_back() {
    for fail_at in [2, 4] {
        let f = fx("192.0.2.0/24\n198.51.100.0/24\n");
        journal::fail_append_after(fail_at);
        assert!(f.apply().is_err(), "fail_at={fail_at}");
        journal::fail_append_after(usize::MAX);
        assert!(f.halves_intact(), "fail_at={fail_at}");
        assert!(f.route("192.0.2.0/24").is_empty() && f.route("198.51.100.0/24").is_empty());
    }
}

#[test]
fn journal_failure_while_removing_halves_rolls_back() {
    let f = fx("192.0.2.0/24\n");
    // desired + owned for one target, then the first removed= append fails.
    journal::fail_append_after(2);
    assert!(f.apply().is_err());
    journal::fail_append_after(usize::MAX);
    assert!(f.halves_intact() && f.route("192.0.2.0/24").is_empty());
}

#[test]
fn add_rejects_route_bound_to_wrong_iface() {
    let f = fx("192.0.2.0/24\n");
    f.sys
        .wrong_iface
        .lock()
        .unwrap()
        .insert("192.0.2.0/24".into());
    assert_eq!(
        f.apply().unwrap_err(),
        "新增路由失敗：192.0.2.0/24 走 10.8.0.1 en0"
    );
    assert!(
        f.route("192.0.2.0/24").is_empty(),
        "mis-bound route must be deleted"
    );
    assert!(f.halves_intact());
}

#[test]
fn recovers_pending_journal_on_start() {
    let f = fx("192.0.2.0/24\n");
    f.add_route("198.51.100.0/24 10.8.0.1 UGSc utun7\n");
    f.sys
        .table
        .lock()
        .unwrap()
        .retain(|r| r.dest != "0.0.0.0/1");
    fs::write(&f.p.state, "gw=10.8.0.1\niface=utun7\napplied=pending\ndesired=198.51.100.0/24\nowned=198.51.100.0/24\nremoved=0.0.0.0/1\n").unwrap();
    f.apply().unwrap();
    assert!(
        f.route("198.51.100.0/24").is_empty(),
        "stale owned route removed"
    );
    assert!(f.via_vpn("192.0.2.0/24"));
    assert_eq!(f.applied().as_deref(), Some("split"));
}

#[test]
fn shell_era_state_file_restores() {
    let f = fx("");
    f.add_route("192.0.2.0/24 10.8.0.1 UGSc utun7\n203.0.113.20/32 10.8.0.1 UGHS utun7\n");
    f.sys
        .table
        .lock()
        .unwrap()
        .retain(|r| !crate::routes::HALVES.contains(&r.dest.as_str()));
    fs::write(&f.p.state, "gw=10.8.0.1\niface=utun7\napplied=split\ndesired=192.0.2.0/24\nowned=192.0.2.0/24\ndesired=203.0.113.20/32\nowned=203.0.113.20/32\nremoved=0.0.0.0/1\nremoved=128.0.0.0/1\n").unwrap();
    restore_routes(&f.sys, &f.p).unwrap();
    assert!(f.halves_intact());
    assert!(f.route("192.0.2.0/24").is_empty() && f.route("203.0.113.20/32").is_empty());
    assert_eq!(
        fs::read_to_string(&f.p.state).unwrap(),
        "gw=10.8.0.1\niface=utun7\napplied=full\n"
    );
}

#[test]
fn restore_skips_route_replaced_by_another_interface() {
    let f = fx("192.0.2.0/24\n");
    f.apply().unwrap();
    {
        let mut t = f.sys.table.lock().unwrap();
        t.retain(|r| r.dest != "192.0.2.0/24");
        t.extend(crate::routes::parse_table(
            "192.0.2.0/24 192.0.2.254 UGSc en0\n",
        ));
    }
    restore_routes(&f.sys, &f.p).unwrap();
    assert_eq!(f.route("192.0.2.0/24")[0].iface, "en0");
}

#[test]
fn failed_route_query_preserves_recovery_journal() {
    let f = fx("");
    let journal_text =
        "gw=10.8.0.1\niface=utun7\napplied=pending\nremoved=0.0.0.0/1\nowned=192.0.2.0/24\n";
    fs::write(&f.p.state, journal_text).unwrap();
    f.sys.fail_netstat(true);
    assert!(restore_routes(&f.sys, &f.p).is_err());
    assert_eq!(fs::read_to_string(&f.p.state).unwrap(), journal_text);
    assert!(f.sys.mutations().is_empty());
}

#[test]
fn restore_rejects_invalid_state() {
    let f = fx("");
    fs::write(&f.p.state, "gw=nope\niface=en0\n").unwrap();
    assert_eq!(
        restore_routes(&f.sys, &f.p).unwrap_err(),
        "無效的路由狀態，保留供人工檢查"
    );
}

#[test]
fn changed_target_list_reapplies() {
    let f = fx("192.0.2.0/24\n");
    f.apply().unwrap();
    fs::write(&f.p.hosts, "198.51.100.0/24\n").unwrap();
    f.apply().unwrap();
    assert!(f.route("192.0.2.0/24").is_empty() && f.via_vpn("198.51.100.0/24"));
}

#[test]
fn rejects_default_and_half_destinations() {
    for host in ["0.0.0.0/0\n", "128.0.0.0/1\n"] {
        let f = fx(host);
        assert_eq!(
            f.apply().unwrap_err(),
            "清單不可包含預設路由 /0 或 VPN 的原始 /1 路由"
        );
    }
}

#[test]
fn dns_failure_aborts_apply() {
    let f = fx("missing.example\n");
    assert_eq!(
        f.apply().unwrap_err(),
        "網域解析失敗：missing.example，保留 VPN 原路由"
    );
    assert!(f.sys.mutations().is_empty());
}

#[test]
fn missing_physical_default_blocks_split() {
    let f = fx("192.0.2.0/24\n");
    f.sys
        .table
        .lock()
        .unwrap()
        .retain(|r| r.dest != "0.0.0.0/0");
    assert_eq!(
        f.apply().unwrap_err(),
        "缺少單一非 VPN 的原始 default 路由，拒絕分流"
    );
}

#[test]
fn wildcard_without_learned_ips_still_splits() {
    let f = fx("*.corp.example\n");
    f.apply().unwrap();
    assert!(f.route("0.0.0.0/1").is_empty());
}

#[test]
fn pure_additions_extend_without_rebuild() {
    let f = fx("*.corp.example\n192.0.2.0/24\n");
    f.apply().unwrap();
    let before = f.sys.mutations().len();
    f.apply_learned(&["198.51.100.1/32"]).unwrap();
    let after = f.sys.mutations()[before..].to_vec();
    assert_eq!(after, ["route -n add -net 198.51.100.1/32 10.8.0.1"]);
}

#[test]
fn conflicting_learned_ip_is_skipped_others_added() {
    let f = fx("*.corp.example\n");
    f.add_route("198.51.100.1/32 192.0.2.1 UGHS en0\n");
    f.apply_learned(&["198.51.100.1/32", "198.51.100.2/32"])
        .unwrap();
    assert_eq!(f.route("198.51.100.1/32")[0].iface, "en0");
    assert!(f.via_vpn("198.51.100.2/32"));
    assert_eq!(f.applied().as_deref(), Some("split"));
}

#[test]
fn idempotent_reapply_preserves_ownership_without_duplicate_journal() {
    let f = fx("203.0.113.99/24\n");
    f.apply().unwrap();
    f.apply().unwrap();
    assert!(f.via_vpn("203.0.113.0/24"));
    assert_eq!(
        fs::read_to_string(&f.p.state)
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("owned="))
            .count(),
        1
    );
}

#[test]
fn conflict_aborts_before_route_mutation_or_journaling() {
    let f = fx("203.0.113.0/24\n");
    f.add_route("203.0.113.0/24 192.0.2.1 UGSc en0\n");
    assert!(f.apply().is_err());
    assert_eq!(f.sys.table.lock().unwrap().len(), 4);
    assert!(!f.p.state.exists());
    assert!(f.sys.mutations().is_empty());
}

#[test]
fn disconnect_cleanup_does_not_recreate_stale_vpn_defaults() {
    let f = fx("192.0.2.0/24\n");
    f.apply().unwrap();
    f.sys.set_ifconfig("");
    restore_routes(&f.sys, &f.p).unwrap();
    for dest in ["0.0.0.0/1", "128.0.0.0/1", "192.0.2.0/24"] {
        assert!(f.route(dest).is_empty());
    }
}

#[test]
fn incremental_add_is_journaled() {
    let f = fx("*.stg.example\n");
    f.apply().unwrap();
    f.apply_learned(&["198.51.100.1/32"]).unwrap();
    let state = fs::read_to_string(&f.p.state).unwrap();
    assert_eq!(
        state
            .lines()
            .filter(|l| *l == "owned=198.51.100.1/32")
            .count(),
        1
    );
    assert_eq!(f.applied().as_deref(), Some("split"));
}

#[test]
fn recovered_transaction_retains_exact_ownership() {
    let f = fx("192.0.2.0/24\n");
    f.apply().unwrap();
    let state = fs::read_to_string(&f.p.state)
        .unwrap()
        .replace("applied=split", "applied=pending");
    fs::write(&f.p.state, state).unwrap();
    f.apply().unwrap();
    assert_eq!(
        fs::read_to_string(&f.p.state)
            .unwrap()
            .lines()
            .filter(|l| l.starts_with("owned="))
            .count(),
        1
    );
}

#[test]
fn wildcard_targets_are_learned_subdomain_ips_only() {
    let f = fx("*.stg.example\n");
    fs::write(&f.p.learned, "a.stg.example 198.51.100.1\nb.x.stg.example 198.51.100.2\nstg.example 198.51.100.3\nother.example 198.51.100.4\nevilstg.example 198.51.100.5\nc.stg.example bogus\na b.stg.example 6.6.6.6\na;b.stg.example 6.6.6.7\nbad..stg.example 6.6.6.8\n.stg.example 6.6.6.9\nx.stg.example 999.1.1.1\nx.stg.example 01.1.1.1\n").unwrap();
    let entries = config::entries(&f.p).unwrap();
    let mut targets = build_targets(&f.sys, &entries).unwrap();
    targets.extend(journal::learned_targets(&f.p, &entries));
    assert_eq!(targets, ["198.51.100.1/32", "198.51.100.2/32"]);
}

#[test]
fn more_specific_conflict_does_not_mutate_or_acquire_route() {
    let f = fx("203.0.113.0/24\n");
    f.add_route("203.0.113.9/32 192.0.2.1 UGSc en0\n");
    assert!(f.apply().is_err());
    assert!(!f.p.state.exists());
    assert_eq!(
        f.route("203.0.113.9/32"),
        [Hop {
            gw: "192.0.2.1".into(),
            iface: "en0".into()
        }]
    );
    assert!(f.sys.mutations().is_empty());
}

#[test]
fn default_rejection_preserves_both_halves() {
    let f = fx("0.0.0.0/0\n");
    assert!(f.apply().is_err());
    assert_eq!(f.sys.table.lock().unwrap().len(), 3);
    assert!(f.halves_intact());
}
