use serde::{Deserialize, Serialize};

const GIB: u64 = 1024 * 1024 * 1024;
pub const SOBER_FLATPAK_ID: &str = "org.vinegarhq.Sober";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProfileConfidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedProfile {
    pub id: String,
    pub name: String,
    pub version: u32,
    pub origin: String,
    pub confidence: ProfileConfidence,
    pub auto_suggest: bool,
    pub main_pid: u32,
    pub main_process: String,
    pub associated_pids: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileProcessCandidate {
    pub pid: u32,
    pub parent_pid: u32,
    pub uid: u32,
    pub name: String,
    pub command: String,
    pub cgroup: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineRecommendation {
    pub tier: String,
    pub default_preset: String,
    pub allow_experimental: bool,
    pub experimental_maximum_low_mb: u64,
    pub visual_history_limit: usize,
    pub recommend_hidden_ui: bool,
    pub warning: Option<String>,
    pub logical_cpus: usize,
    pub cpu_warning: Option<String>,
}

pub fn sober_profile_toml() -> &'static str {
    include_str!("../../profiles/sober-roblox.toml")
}

pub fn detect_sober(candidates: &[ProfileProcessCandidate]) -> Option<DetectedProfile> {
    let flatpak_marker = SOBER_FLATPAK_ID.to_ascii_lowercase();
    let mut exact = candidates
        .iter()
        .filter(|candidate| {
            let cgroup = candidate.cgroup.to_ascii_lowercase();
            let command = candidate.command.to_ascii_lowercase();
            cgroup.contains(&flatpak_marker)
                || command
                    .split_whitespace()
                    .any(|part| part == flatpak_marker)
        })
        .collect::<Vec<_>>();
    exact.sort_unstable_by_key(|candidate| candidate.pid);
    if let Some(main) = exact.first() {
        let cgroup_key = sober_cgroup_key(&main.cgroup);
        let mut associated_pids = candidates
            .iter()
            .filter(|candidate| {
                candidate.uid == main.uid
                    && (candidate
                        .cgroup
                        .to_ascii_lowercase()
                        .contains(&flatpak_marker)
                        || (!cgroup_key.is_empty() && candidate.cgroup.starts_with(&cgroup_key)))
            })
            .map(|candidate| candidate.pid)
            .collect::<Vec<_>>();
        if cgroup_key.is_empty() {
            associated_pids.push(main.pid);
            loop {
                let before = associated_pids.len();
                for candidate in candidates {
                    if candidate.uid == main.uid
                        && associated_pids.contains(&candidate.parent_pid)
                        && !associated_pids.contains(&candidate.pid)
                    {
                        associated_pids.push(candidate.pid);
                    }
                }
                if associated_pids.len() == before {
                    break;
                }
            }
        }
        associated_pids.sort_unstable();
        associated_pids.dedup();
        return Some(DetectedProfile {
            id: "sober-roblox".to_owned(),
            name: "Sober / Roblox".to_owned(),
            version: 1,
            origin: "Flatpak".to_owned(),
            confidence: if main.cgroup.to_ascii_lowercase().contains(&flatpak_marker) {
                ProfileConfidence::High
            } else {
                ProfileConfidence::Medium
            },
            auto_suggest: true,
            main_pid: main.pid,
            main_process: main.name.chars().take(128).collect(),
            associated_pids,
        });
    }

    candidates.iter().find_map(|candidate| {
        let diagnostic = format!("{} {}", candidate.name, candidate.command).to_ascii_lowercase();
        (diagnostic.contains("sober") || diagnostic.contains("roblox")).then(|| DetectedProfile {
            id: "sober-roblox".to_owned(),
            name: "Sober / Roblox (possível)".to_owned(),
            version: 1,
            origin: "nome diagnóstico".to_owned(),
            confidence: ProfileConfidence::Low,
            auto_suggest: false,
            main_pid: candidate.pid,
            main_process: candidate.name.chars().take(128).collect(),
            associated_pids: vec![candidate.pid],
        })
    })
}

pub fn machine_recommendation(total_memory_bytes: u64) -> MachineRecommendation {
    machine_recommendation_for(
        total_memory_bytes,
        std::thread::available_parallelism().map_or(1, usize::from),
    )
}

pub fn machine_recommendation_for(
    total_memory_bytes: u64,
    logical_cpus: usize,
) -> MachineRecommendation {
    let cpu_warning = (logical_cpus <= 2).then(|| {
        "2 CPUs: mantenha a UI oculta e investigue scans que ultrapassem o intervalo".to_owned()
    });
    if total_memory_bytes <= 2 * GIB {
        MachineRecommendation {
            tier: "2 GiB".to_owned(),
            default_preset: "Safe".to_owned(),
            allow_experimental: false,
            experimental_maximum_low_mb: 0,
            visual_history_limit: 60,
            recommend_hidden_ui: true,
            warning: Some(
                "2 GiB pode ser insuficiente para Sober / Roblox e um desktop completo".to_owned(),
            ),
            logical_cpus,
            cpu_warning,
        }
    } else if total_memory_bytes <= 4 * GIB {
        MachineRecommendation {
            tier: "4 GiB".to_owned(),
            default_preset: "Balanced".to_owned(),
            allow_experimental: true,
            experimental_maximum_low_mb: 256,
            visual_history_limit: 150,
            recommend_hidden_ui: true,
            warning: Some(
                "monitore swap e PSI; mantenha a interface oculta durante o jogo".to_owned(),
            ),
            logical_cpus,
            cpu_warning,
        }
    } else {
        MachineRecommendation {
            tier: "8 GiB+".to_owned(),
            default_preset: "Balanced".to_owned(),
            allow_experimental: true,
            experimental_maximum_low_mb: 512,
            visual_history_limit: 300,
            recommend_hidden_ui: false,
            warning: None,
            logical_cpus,
            cpu_warning,
        }
    }
}

fn sober_cgroup_key(cgroup: &str) -> String {
    let lower = cgroup.to_ascii_lowercase();
    let Some(position) = lower.find(&SOBER_FLATPAK_ID.to_ascii_lowercase()) else {
        return String::new();
    };
    let tail = &cgroup[position..];
    let end = tail.find('/').unwrap_or(tail.len());
    cgroup[..position + end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::{
        detect_sober, machine_recommendation, machine_recommendation_for, ProfileConfidence,
        ProfileProcessCandidate,
    };

    fn candidate(pid: u32, name: &str, command: &str, cgroup: &str) -> ProfileProcessCandidate {
        ProfileProcessCandidate {
            pid,
            parent_pid: 1,
            uid: 1000,
            name: name.to_owned(),
            command: command.to_owned(),
            cgroup: cgroup.to_owned(),
        }
    }

    #[test]
    fn flatpak_cgroup_is_high_confidence_and_collects_late_members() {
        let cgroup = "/user.slice/app-flatpak-org.vinegarhq.Sober-42.scope";
        let detection = detect_sober(&[
            candidate(40, "bwrap", "flatpak run org.vinegarhq.Sober", cgroup),
            candidate(41, "sober", "sober", &format!("{cgroup}/child")),
            candidate(99, "late-renderer", "renderer", &format!("{cgroup}/child")),
        ])
        .unwrap();
        assert_eq!(detection.confidence, ProfileConfidence::High);
        assert!(detection.auto_suggest);
        assert_eq!(detection.associated_pids, vec![40, 41, 99]);
    }

    #[test]
    fn name_alone_is_diagnostic_and_never_auto_suggests() {
        let detection = detect_sober(&[candidate(
            50,
            "sober-helper",
            "unrelated sober helper",
            "/user.slice/unrelated.scope",
        )])
        .unwrap();
        assert_eq!(detection.confidence, ProfileConfidence::Low);
        assert!(!detection.auto_suggest);
    }

    #[test]
    fn exact_flatpak_launcher_uses_same_uid_process_tree_fallback() {
        let mut launcher = candidate(
            40,
            "flatpak",
            "flatpak run org.vinegarhq.Sober",
            "/user.slice",
        );
        launcher.parent_pid = 20;
        let mut child = candidate(41, "bwrap", "bwrap", "/user.slice");
        child.parent_pid = 40;
        let mut grandchild = candidate(42, "renderer", "renderer", "/user.slice");
        grandchild.parent_pid = 41;
        let mut foreign = candidate(43, "renderer", "renderer", "/user.slice");
        foreign.parent_pid = 40;
        foreign.uid = 1001;
        let detection = detect_sober(&[launcher, child, grandchild, foreign]).unwrap();
        assert_eq!(detection.confidence, ProfileConfidence::Medium);
        assert_eq!(detection.associated_pids, vec![40, 41, 42]);
    }

    #[test]
    fn memory_tiers_are_conservative() {
        let two = machine_recommendation(2 * 1024 * 1024 * 1024);
        let four = machine_recommendation(4 * 1024 * 1024 * 1024);
        let eight = machine_recommendation(8 * 1024 * 1024 * 1024);
        assert_eq!(two.default_preset, "Safe");
        assert!(!two.allow_experimental);
        assert_eq!(four.experimental_maximum_low_mb, 256);
        assert_eq!(eight.experimental_maximum_low_mb, 512);
        assert!(two.visual_history_limit < four.visual_history_limit);
        assert!(machine_recommendation_for(4 * 1024 * 1024 * 1024, 2)
            .cpu_warning
            .is_some());
    }
}
