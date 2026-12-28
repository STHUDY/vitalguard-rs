//! 进程分类与优先级规则：关键进程保护域、`[priority.rules]` 匹配、cgroup 有效优先级。

use std::collections::{BTreeMap, BTreeSet};

use crate::config::{Config, PriorityRule};
use crate::core::model::{
    CgroupClassification, CgroupPath, Classification, ProcessClassification, ProcessKind,
    ProcessSample, Snapshot,
};

/// Precompiled wildcard pattern supporting `*` (any sequence) and `?` (one character).
///
/// Literal patterns avoid all allocations; ASCII wildcard patterns use a
/// byte-level matcher; non-ASCII wildcard patterns fall back to char matching.
#[derive(Debug, Clone)]
struct GlobPattern {
    kind: GlobKind,
}

#[derive(Debug, Clone)]
enum GlobKind {
    Literal(String),
    Wildcard {
        chars: Vec<char>,
        ascii: Option<Vec<u8>>,
    },
}

impl GlobPattern {
    fn new(pattern: &str) -> Self {
        if pattern.contains('*') || pattern.contains('?') {
            let chars: Vec<char> = pattern.chars().collect();
            let ascii = pattern.is_ascii().then(|| pattern.as_bytes().to_vec());
            Self {
                kind: GlobKind::Wildcard { chars, ascii },
            }
        } else {
            Self {
                kind: GlobKind::Literal(pattern.to_string()),
            }
        }
    }

    fn matches(&self, text: &str) -> bool {
        match &self.kind {
            GlobKind::Literal(literal) => literal == text,
            GlobKind::Wildcard { chars, ascii } => {
                if let Some(pattern) = ascii
                    && text.is_ascii()
                {
                    return glob_match_bytes(pattern, text.as_bytes());
                }
                glob_match_chars(chars, text)
            }
        }
    }
}

fn glob_match_bytes(pattern: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == b'?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == b'*' {
            star = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(si) = star {
            pi = si + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }
    pi == pattern.len()
}

fn glob_match_chars(pattern: &[char], text: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(si) = star {
            pi = si + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == '*' {
        pi += 1;
    }
    pi == pattern.len()
}

/// Wildcard matching supporting `*` (any sequence) and `?` (one character).
/// Kept as a public convenience API; internal matching uses precompiled patterns.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    GlobPattern::new(pattern).matches(text)
}

#[derive(Debug, Clone)]
struct CompiledRule {
    class: String,
    comm: Vec<GlobPattern>,
    exe: Vec<GlobPattern>,
    cgroup_prefix: Option<CgroupPath>,
    uid: Option<u32>,
}

impl CompiledRule {
    fn from_config(rule: &PriorityRule) -> Self {
        Self {
            class: rule.class.clone(),
            comm: rule
                .comm
                .iter()
                .map(|pattern| GlobPattern::new(pattern))
                .collect(),
            exe: rule
                .exe
                .iter()
                .map(|pattern| GlobPattern::new(pattern))
                .collect(),
            cgroup_prefix: rule
                .cgroup_prefix
                .as_ref()
                .map(|p| CgroupPath::new(p.as_str())),
            uid: rule.uid,
        }
    }
}

/// 分类器：由配置解析出的关键进程模式、规则表、类 rank 与显式保护 cgroup。
pub struct Classifier {
    critical_patterns: Vec<GlobPattern>,
    rules: Vec<CompiledRule>,
    ranks: BTreeMap<String, u16>,
    default_class: String,
    protect_class: String,
    explicit_protected: Vec<CgroupPath>,
}

impl Classifier {
    /// 从配置构建分类器；关键进程名单全部来自配置文件（代码中无内置默认进程）。
    pub fn from_config(cfg: &Config) -> Self {
        let critical_patterns = cfg
            .protection
            .critical_processes
            .iter()
            .map(|pattern| GlobPattern::new(pattern))
            .collect();

        Self {
            critical_patterns,
            rules: cfg
                .priority
                .rules
                .iter()
                .map(CompiledRule::from_config)
                .collect(),
            ranks: cfg.resolved_class_ranks(),
            default_class: cfg.priority.default_class.clone(),
            protect_class: cfg.priority.protect_class.clone(),
            explicit_protected: cfg
                .protection
                .protected_cgroups
                .iter()
                .map(|p| CgroupPath::new(p.as_str()))
                .collect(),
        }
    }

    pub fn class_ranks(&self) -> &BTreeMap<String, u16> {
        &self.ranks
    }

    fn rank_of(&self, class: &str) -> u16 {
        self.ranks.get(class).copied().unwrap_or(u16::MAX)
    }

    fn matches_critical(&self, proc: &ProcessSample) -> bool {
        self.critical_patterns
            .iter()
            .any(|pattern| matches_program(pattern, proc))
    }

    fn match_rule_class(&self, proc: &ProcessSample) -> Option<&str> {
        for rule in &self.rules {
            if rule_matches(rule, proc) {
                return Some(rule.class.as_str());
            }
        }
        None
    }

    fn is_explicitly_protected(&self, cgroup: &CgroupPath) -> bool {
        self.explicit_protected
            .iter()
            .any(|prefix| cgroup.is_same_or_descendant_of(prefix))
    }

    /// 对一次快照执行分类：
    /// 1) 标记内核线程/PID 1/僵尸/守护进程自身为 `Skip`；
    /// 2) 按关键名单与规则分配优先级类；
    /// 3) 计算受保护叶子 cgroup 的祖先闭包（不包含 `/`）；
    /// 4) 判定每个进程 `Critical` / `IsolatePid` / `ThrottleGroup`，并聚合 cgroup 有效类。
    pub fn classify(&self, snapshot: &Snapshot, own_pid: Option<u32>) -> Classification {
        struct Draft<'a> {
            proc: &'a ProcessSample,
            class: String,
            rank: u16,
            skip: bool,
            protected_process: bool,
        }

        // Pass 1: assign priority class and decide per-process skip/protection.
        let mut drafts: Vec<Draft<'_>> = Vec::with_capacity(snapshot.processes.len());
        for proc in &snapshot.processes {
            let skip = proc.key.pid == 1
                || own_pid == Some(proc.key.pid)
                || proc.is_kernel_thread
                || proc.state.starts_with('Z');

            let class = if self.matches_critical(proc) {
                self.protect_class.clone()
            } else {
                self.match_rule_class(proc)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| self.default_class.clone())
            };
            let rank = self.rank_of(&class);
            let protected_process = !skip && class == self.protect_class;
            drafts.push(Draft {
                proc,
                class,
                rank,
                skip,
                protected_process,
            });
        }

        // Pass 2: ancestor closure of protected processes' leaf cgroups
        // (excluding `/`), so no ancestor cgroup can be limited as a group.
        let mut critical_closure: BTreeSet<CgroupPath> = BTreeSet::new();
        for draft in &drafts {
            if draft.protected_process {
                for path in draft.proc.cgroup.ancestors_excluding_root() {
                    critical_closure.insert(path);
                }
            }
        }

        let is_protected_cgroup = |path: &CgroupPath| -> bool {
            critical_closure.contains(path) || self.is_explicitly_protected(path)
        };

        // Pass 3: classify each process and compute per-cgroup effective class.
        let mut processes = Vec::with_capacity(drafts.len());
        let mut cgroup_acc: BTreeMap<CgroupPath, (String, u16, bool, usize)> = BTreeMap::new();

        for draft in &drafts {
            let cgroup_protected = is_protected_cgroup(&draft.proc.cgroup);
            let kind = if draft.skip {
                ProcessKind::Skip
            } else if draft.protected_process {
                ProcessKind::Critical
            } else if cgroup_protected {
                ProcessKind::IsolatePid
            } else {
                ProcessKind::ThrottleGroup
            };

            processes.push(ProcessClassification {
                key: draft.proc.key,
                comm: draft.proc.comm.clone(),
                cgroup: draft.proc.cgroup.clone(),
                priority_class: draft.class.clone(),
                priority_rank: draft.rank,
                kind,
                cgroup_protected,
            });

            if draft.skip {
                continue;
            }
            let entry = cgroup_acc
                .entry(draft.proc.cgroup.clone())
                .or_insert_with(|| (draft.class.clone(), draft.rank, cgroup_protected, 0));
            if draft.rank < entry.1 {
                entry.0 = draft.class.clone();
                entry.1 = draft.rank;
            }
            entry.2 = is_protected_cgroup(&draft.proc.cgroup);
            entry.3 += 1;
        }

        let cgroups: Vec<CgroupClassification> = cgroup_acc
            .into_iter()
            .map(
                |(cgroup, (effective_class, effective_rank, protected, member_count))| {
                    CgroupClassification {
                        cgroup,
                        effective_class,
                        effective_rank,
                        protected,
                        member_count,
                    }
                },
            )
            .collect();

        let protected_cgroups: Vec<CgroupPath> = cgroups
            .iter()
            .filter(|c| c.protected)
            .map(|c| c.cgroup.clone())
            .collect();

        processes.sort_by_key(|p| (p.key.pid, p.key.starttime));

        Classification {
            processes,
            cgroups,
            protected_cgroups,
        }
    }
}

/// 取路径最后一段（用于匹配被内核截断的 comm 对应的可执行文件名）。
fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Match a `comm`-style pattern against the process name.
///
/// `/proc/<pid>/comm` is truncated to 15 bytes by the kernel, so the basename
/// of `exe` and `argv[0]` are also matched to support untruncated patterns.
fn matches_program(pattern: &GlobPattern, proc: &ProcessSample) -> bool {
    if pattern.matches(&proc.comm) {
        return true;
    }
    if let Some(exe) = &proc.exe
        && (pattern.matches(exe) || pattern.matches(basename(exe)))
    {
        return true;
    }
    if let Some(argv0) = proc.cmdline.first()
        && (pattern.matches(argv0) || pattern.matches(basename(argv0)))
    {
        return true;
    }
    false
}

fn rule_matches(rule: &CompiledRule, proc: &ProcessSample) -> bool {
    if !rule.comm.is_empty()
        && !rule
            .comm
            .iter()
            .any(|pattern| matches_program(pattern, proc))
    {
        return false;
    }

    if !rule.exe.is_empty() {
        let exe_match = proc
            .exe
            .as_ref()
            .is_some_and(|exe| rule.exe.iter().any(|pattern| pattern.matches(exe)))
            || proc.cmdline.first().is_some_and(|argv0| {
                argv0.starts_with('/') && rule.exe.iter().any(|pattern| pattern.matches(argv0))
            });
        if !exe_match {
            return false;
        }
    }

    if let Some(prefix) = &rule.cgroup_prefix
        && !proc.cgroup.is_same_or_descendant_of(prefix)
    {
        return false;
    }

    if let Some(uid) = rule.uid
        && proc.uid != uid
    {
        return false;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::core::model::{ProcessKey, ProcessSample, PsiLine, PsiStats};

    /// 测试用配置：从仓库随附的多个配置文件加载（关键进程名单来自配置而非代码）。
    fn test_cfg() -> Config {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        Config::load_files(&[
            root.join("config/10-system.toml"),
            root.join("config/20-desktop.toml"),
        ])
        .expect("shipped config files should load")
    }

    fn psi() -> PsiStats {
        let line = PsiLine {
            avg10: 0.0,
            avg60: 0.0,
            avg300: 0.0,
            total: 0,
        };
        PsiStats {
            some: line,
            full: line,
        }
    }

    fn proc(pid: u32, comm: &str, cgroup: &str) -> ProcessSample {
        ProcessSample {
            key: ProcessKey {
                pid,
                starttime: 100 + u64::from(pid),
            },
            comm: comm.to_string(),
            state: "S".to_string(),
            uid: 1000,
            cgroup: CgroupPath::new(cgroup),
            read_bps: 0,
            write_bps: 0,
            read_bytes_total: 0,
            write_bytes_total: 0,
            exe: None,
            cmdline: vec![comm.to_string()],
            is_kernel_thread: false,
        }
    }

    fn snapshot(processes: Vec<ProcessSample>) -> Snapshot {
        Snapshot {
            collected_at_unix_ms: 0,
            interval_ms: 1000,
            psi: psi(),
            cpu_pressure: None,
            memory_pressure: None,
            memory: None,
            writeback: None,
            devices: Vec::new(),
            processes,
            cgroups: Vec::new(),
        }
    }

    #[test]
    fn default_config_has_no_hardcoded_critical_processes() {
        let classifier = Classifier::from_config(&Config::default());
        let snap = snapshot(vec![
            proc(10, "kwin_wayland", "/user.slice/u/session.scope"),
            proc(11, "sshd", "/system.slice/ssh.service"),
        ]);
        let result = classifier.classify(&snap, None);
        for p in &result.processes {
            assert_eq!(
                p.kind,
                ProcessKind::ThrottleGroup,
                "{} should not be critical without config",
                p.comm
            );
        }
        assert!(result.protected_cgroups.is_empty());
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("kwin_*", "kwin_wayland"));
        assert!(glob_match("kwin_*", "kwin_"));
        assert!(!glob_match("kwin_*", "Kwin_wayland"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "ac"));
        assert!(glob_match("xdg-desktop-portal*", "xdg-desktop-portal-kde"));
        assert!(glob_match("a*b*c", "axxbyyc"));
        assert!(!glob_match("a*b*c", "axxbyy"));
        assert!(glob_match("", ""));
        assert!(glob_match("进程*", "进程管理器"));
        assert!(glob_match("a?c", "a中c"));
        assert!(!glob_match("a?c", "a中中c"));
    }

    #[test]
    fn builtin_critical_ui_and_ssh() {
        let cfg = test_cfg();
        let classifier = Classifier::from_config(&cfg);
        let snap = snapshot(vec![
            proc(10, "kwin_wayland", "/user.slice/u/app.slice/konsole.scope"),
            proc(11, "sshd", "/system.slice/sshd.service"),
            proc(12, "fcitx5", "/user.slice/u/app.slice/fcitx.scope"),
            proc(13, "cargo", "/user.slice/u/app.slice/konsole.scope"),
        ]);
        let result = classifier.classify(&snap, None);

        let kwin = result.process(&snap.processes[0].key).unwrap();
        assert_eq!(kwin.kind, ProcessKind::Critical);
        assert_eq!(kwin.priority_class, "critical");
        assert_eq!(kwin.priority_rank, 0);

        let sshd = result.process(&snap.processes[1].key).unwrap();
        assert_eq!(sshd.kind, ProcessKind::Critical);

        let fcitx = result.process(&snap.processes[2].key).unwrap();
        assert_eq!(fcitx.kind, ProcessKind::Critical);

        // cargo shares a protected cgroup with kwin: it must not be group-limited.
        let cargo = result.process(&snap.processes[3].key).unwrap();
        assert_eq!(cargo.kind, ProcessKind::IsolatePid);
        assert!(cargo.cgroup_protected);
        assert!(
            result
                .protected_cgroups
                .contains(&CgroupPath::new("/user.slice/u/app.slice/konsole.scope"))
        );
        // sshd's ancestor slice is protected too.
        assert!(
            result
                .protected_cgroups
                .iter()
                .any(|c| c.as_str() == "/system.slice/sshd.service")
        );
    }

    #[test]
    fn sibling_cgroup_is_not_protected_by_ancestor_closure() {
        let cfg = test_cfg();
        let classifier = Classifier::from_config(&cfg);
        let snap = snapshot(vec![
            proc(
                10,
                "kwin_wayland",
                "/user.slice/user-1000.slice/app.slice/konsole.scope",
            ),
            proc(
                11,
                "cargo",
                "/user.slice/user-1000.slice/app.slice/other.scope",
            ),
        ]);
        let result = classifier.classify(&snap, None);
        let cargo = result.process(&snap.processes[1].key).unwrap();
        assert_eq!(cargo.kind, ProcessKind::ThrottleGroup);
        assert!(!cargo.cgroup_protected);
    }

    #[test]
    fn ancestor_member_is_protected() {
        let cfg = test_cfg();
        let classifier = Classifier::from_config(&cfg);
        let snap = snapshot(vec![
            proc(10, "kwin_wayland", "/user.slice/app.slice/konsole.scope"),
            proc(11, "helper", "/user.slice/app.slice"),
        ]);
        let result = classifier.classify(&snap, None);
        let helper = result.process(&snap.processes[1].key).unwrap();
        assert_eq!(helper.kind, ProcessKind::IsolatePid);
        assert!(helper.cgroup_protected);
    }

    #[test]
    fn explicit_protected_cgroups_use_prefix_boundary() {
        let mut cfg = test_cfg();
        cfg.protection.protected_cgroups = vec!["/system.slice/backup.slice".to_string()];
        let classifier = Classifier::from_config(&cfg);
        let snap = snapshot(vec![
            proc(10, "rsync", "/system.slice/backup.slice/job.scope"),
            proc(11, "rsync", "/system.slice/backup.slice2/job.scope"),
        ]);
        let result = classifier.classify(&snap, None);
        assert_eq!(
            result.process(&snap.processes[0].key).unwrap().kind,
            ProcessKind::IsolatePid
        );
        assert_eq!(
            result.process(&snap.processes[1].key).unwrap().kind,
            ProcessKind::ThrottleGroup
        );
    }

    #[test]
    fn rules_follow_declaration_order_and_and_semantics() {
        let mut cfg = test_cfg();
        cfg.priority.rules = vec![
            PriorityRule {
                class: "bulk".to_string(),
                comm: vec!["cargo".to_string()],
                exe: Vec::new(),
                cgroup_prefix: Some("/system.slice/ci.slice".to_string()),
                uid: None,
            },
            PriorityRule {
                class: "interactive".to_string(),
                comm: vec!["cargo".to_string()],
                exe: Vec::new(),
                cgroup_prefix: None,
                uid: None,
            },
        ];
        let classifier = Classifier::from_config(&cfg);
        let snap = snapshot(vec![
            proc(10, "cargo", "/system.slice/ci.slice/job.scope"),
            proc(11, "cargo", "/user.slice/u/session.scope"),
        ]);
        let result = classifier.classify(&snap, None);
        assert_eq!(
            result
                .process(&snap.processes[0].key)
                .unwrap()
                .priority_class,
            "bulk"
        );
        assert_eq!(
            result.process(&snap.processes[0].key).unwrap().kind,
            ProcessKind::ThrottleGroup
        );
        assert_eq!(
            result
                .process(&snap.processes[1].key)
                .unwrap()
                .priority_class,
            "interactive"
        );
        assert_eq!(
            result.process(&snap.processes[1].key).unwrap().kind,
            ProcessKind::ThrottleGroup
        );
    }

    #[test]
    fn rule_matching_exe_uid_and_cgroup_prefix() {
        let mut cfg = test_cfg();
        cfg.priority.rules = vec![
            PriorityRule {
                class: "bulk".to_string(),
                comm: Vec::new(),
                exe: vec!["/usr/bin/rsync".to_string()],
                cgroup_prefix: None,
                uid: Some(1000),
            },
            PriorityRule {
                class: "bulk".to_string(),
                comm: Vec::new(),
                exe: Vec::new(),
                cgroup_prefix: Some("/system.slice/backup.service".to_string()),
                uid: None,
            },
        ];
        let classifier = Classifier::from_config(&cfg);
        let mut rsync = proc(10, "rsync", "/user.slice/u/session.scope");
        rsync.exe = Some("/usr/bin/rsync".to_string());
        let mut rsync_other_uid = proc(11, "rsync", "/user.slice/u/session.scope");
        rsync_other_uid.exe = Some("/usr/bin/rsync".to_string());
        rsync_other_uid.uid = 2000;
        let backup = proc(12, "tar", "/system.slice/backup.service");
        let snap = snapshot(vec![rsync, rsync_other_uid, backup]);
        let result = classifier.classify(&snap, None);
        assert_eq!(
            result
                .process(&snap.processes[0].key)
                .unwrap()
                .priority_class,
            "bulk"
        );
        assert_eq!(
            result
                .process(&snap.processes[1].key)
                .unwrap()
                .priority_class,
            "normal"
        );
        assert_eq!(
            result
                .process(&snap.processes[2].key)
                .unwrap()
                .priority_class,
            "bulk"
        );
    }

    #[test]
    fn exe_matching_handles_truncated_comm() {
        let mut cfg = test_cfg();
        cfg.priority.rules = vec![PriorityRule {
            class: "bulk".to_string(),
            comm: Vec::new(),
            exe: vec!["/usr/bin/updatedb".to_string()],
            cgroup_prefix: None,
            uid: None,
        }];
        let classifier = Classifier::from_config(&cfg);
        let mut p = proc(10, "updatedb", "/system.slice/updatedb.service");
        p.exe = Some("/usr/bin/updatedb".to_string());
        let snap = snapshot(vec![p]);
        let result = classifier.classify(&snap, None);
        assert_eq!(
            result
                .process(&snap.processes[0].key)
                .unwrap()
                .priority_class,
            "bulk"
        );
    }

    #[test]
    fn rule_can_assign_protect_class_and_protect_group() {
        let mut cfg = test_cfg();
        cfg.priority.rules = vec![PriorityRule {
            class: "critical".to_string(),
            comm: vec!["my-game".to_string()],
            exe: Vec::new(),
            cgroup_prefix: None,
            uid: None,
        }];
        let classifier = Classifier::from_config(&cfg);
        let snap = snapshot(vec![
            proc(10, "my-game", "/user.slice/u/app.slice/game.scope"),
            proc(11, "worker", "/user.slice/u/app.slice/game.scope"),
        ]);
        let result = classifier.classify(&snap, None);
        assert_eq!(
            result.process(&snap.processes[0].key).unwrap().kind,
            ProcessKind::Critical
        );
        assert_eq!(
            result.process(&snap.processes[1].key).unwrap().kind,
            ProcessKind::IsolatePid
        );
    }

    #[test]
    fn skips_pid1_kernel_threads_zombies_and_own_pid() {
        let cfg = test_cfg();
        let classifier = Classifier::from_config(&cfg);
        let mut kernel = proc(2, "kthreadd", "/");
        kernel.is_kernel_thread = true;
        kernel.exe = None;
        kernel.cmdline.clear();
        let mut zombie = proc(12, "zombie", "/system.slice/z.service");
        zombie.state = "Z".to_string();
        let snap = snapshot(vec![
            proc(1, "systemd", "/init.scope"),
            kernel,
            zombie,
            proc(99, "vitalguard-rs", "/system.slice/vitalguard-rs.service"),
        ]);
        let result = classifier.classify(&snap, Some(99));
        for p in &snap.processes {
            assert_eq!(
                result.process(&p.key).unwrap().kind,
                ProcessKind::Skip,
                "{} should be skipped",
                p.comm
            );
        }
        assert!(result.protected_cgroups.is_empty());
    }

    #[test]
    fn cgroup_effective_class_is_highest_priority_member() {
        let mut cfg = test_cfg();
        cfg.priority.rules = vec![PriorityRule {
            class: "bulk".to_string(),
            comm: vec!["cargo".to_string()],
            exe: Vec::new(),
            cgroup_prefix: None,
            uid: None,
        }];
        let classifier = Classifier::from_config(&cfg);
        let snap = snapshot(vec![
            proc(10, "firefox", "/user.slice/u/app.slice/browser.scope"),
            proc(11, "cargo", "/user.slice/u/app.slice/browser.scope"),
        ]);
        let result = classifier.classify(&snap, None);
        let cg = result
            .cgroup(&CgroupPath::new("/user.slice/u/app.slice/browser.scope"))
            .unwrap();
        assert_eq!(cg.effective_class, "normal");
        assert_eq!(cg.effective_rank, 2);
        assert_eq!(cg.member_count, 2);
    }
}
