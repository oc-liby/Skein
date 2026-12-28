//! Generates explicit, administrator-facing install commands and service
//! definitions for the regular Skein node Agent. No hidden persistence or
//! command-and-control behavior is generated.

use base64::Engine as _;
use serde_json::json;
use skein_types::{
    AgentConfig, DirectMode, LoopbackServiceProxy, NodeInstallCommandParams,
    NodeInstallCommandResult, ServerEndpoints, SkeinError, SkeinResult, validate_service_proxies,
};

pub fn render_install_command(
    params: &NodeInstallCommandParams,
    ca_pem: &str,
    service_mode: &str,
) -> SkeinResult<NodeInstallCommandResult> {
    validate_service_proxies(&params.service_proxies)?;
    let platform = params
        .platform
        .clone()
        .unwrap_or_else(|| std::env::consts::OS.to_owned());
    let binary = params
        .agent_binary_path
        .clone()
        .unwrap_or_else(|| "skein-agent".to_owned());
    let token = shell_quote(&params.enrollment_token);
    let binary_shell = shell_quote(&binary);
    let notes = vec![
        "The enrollment token is single-use and short-lived; it is not written into config files or service units."
            .to_owned(),
        "The Agent is a standard node service that connects outbound to your own coordination/relay servers; no inbound firewall port is required."
            .to_owned(),
        "Uninstalling removes the service, binary, and configuration/data directories listed below."
            .to_owned(),
    ];
    match platform.as_str() {
        "linux" => {
            let dir = if service_mode == "user" {
                "$HOME/.local/share/skein-agent"
            } else {
                "/var/lib/skein-agent"
            };
            let cfg_dir = if service_mode == "user" {
                "$HOME/.config/skein-agent"
            } else {
                "/etc/skein-agent"
            };
            let config_json = json!({
                "server": {
                    "coordination_url": params.coordination_url,
                    "relay_url": params.relay_url,
                    "failover_coordination_urls": params.failover_coordination_urls,
                    "failover_relay_urls": params.failover_relay_urls,
                },
                "network_id": params.network_id,
                "node_name": params.node_name,
                "data_dir": dir,
                "ca_file": format!("{cfg_dir}/ca.crt"),
                "capabilities": ["ipv4", "quic", "udp", "tcp-fallback", "tun", "hole-punch"],
                "direct_mode": DirectMode::Auto,
                "service_proxies": params.service_proxies,
            });
            let config_text = serde_json::to_string_pretty(&config_json).unwrap_or_default();
            if service_mode == "user" {
                let unit = "[Unit]\nDescription=Skein Virtual-LAN Node Agent\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart=%h/.local/bin/skein-agent run --config %h/.config/skein-agent/config.json\nRestart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n".to_owned();
                let install = format!(
                    "set -euo pipefail\nmkdir -p ~/.local/bin ~/.config/skein-agent ~/.local/share/skein-agent\ninstall -m 0755 {binary_shell} ~/.local/bin/skein-agent\ncat > ~/.config/skein-agent/ca.crt <<'SKEIN_CA_EOF'\n{ca_pem}\nSKEIN_CA_EOF\ncat > ~/.config/skein-agent/config.json <<'SKEIN_CFG_EOF'\n{config_text}\nSKEIN_CFG_EOF\nmkdir -p ~/.config/systemd/user\ncat > ~/.config/systemd/user/skein-agent.service <<'SKEIN_UNIT_EOF'\n{unit}SKEIN_UNIT_EOF\nSKEIN_ENROLL_TOKEN={token} ~/.local/bin/skein-agent enroll --config ~/.config/skein-agent/config.json\nsystemctl --user daemon-reload\nsystemctl --user enable --now skein-agent\n"
                );
                let uninstall = "systemctl --user disable --now skein-agent || true\nrm -f ~/.config/systemd/user/skein-agent.service ~/.local/bin/skein-agent\nrm -rf ~/.config/skein-agent ~/.local/share/skein-agent\nsystemctl --user daemon-reload || true\n".to_owned();
                return Ok(NodeInstallCommandResult {
                    platform,
                    install_command: install,
                    service_unit: unit,
                    uninstall_command: uninstall,
                    notes,
                });
            }
            let unit = "[Unit]\nDescription=Skein Virtual-LAN Node Agent\nWants=network-online.target\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart=/usr/local/bin/skein-agent run --config /etc/skein-agent/config.json\nRestart=on-failure\nRestartSec=3\nNoNewPrivileges=true\nAmbientCapabilities=CAP_NET_ADMIN\nCapabilityBoundingSet=CAP_NET_ADMIN\nProtectSystem=strict\nProtectHome=true\nReadWritePaths=/var/lib/skein-agent\nPrivateTmp=true\n\n[Install]\nWantedBy=multi-user.target\n".to_owned();
            let install = format!(
                "set -euo pipefail\nsudo install -d -m 0755 /etc/skein-agent /var/lib/skein-agent\nsudo install -m 0755 {binary_shell} /usr/local/bin/skein-agent\nsudo tee /etc/skein-agent/ca.crt >/dev/null <<'SKEIN_CA_EOF'\n{ca_pem}\nSKEIN_CA_EOF\nsudo tee /etc/skein-agent/config.json >/dev/null <<'SKEIN_CFG_EOF'\n{config_text}\nSKEIN_CFG_EOF\nsudo tee /etc/systemd/system/skein-agent.service >/dev/null <<'SKEIN_UNIT_EOF'\n{unit}SKEIN_UNIT_EOF\nsudo env SKEIN_ENROLL_TOKEN={token} /usr/local/bin/skein-agent enroll --config /etc/skein-agent/config.json\nsudo systemctl daemon-reload\nsudo systemctl enable --now skein-agent\n"
            );
            let uninstall = "sudo systemctl disable --now skein-agent || true\nsudo rm -f /etc/systemd/system/skein-agent.service /usr/local/bin/skein-agent\nsudo rm -rf /etc/skein-agent /var/lib/skein-agent\nsudo systemctl daemon-reload || true\n".to_owned();
            Ok(NodeInstallCommandResult {
                platform,
                install_command: install,
                service_unit: unit,
                uninstall_command: uninstall,
                notes,
            })
        }
        "macos" => {
            let config_json = json!({
                "server": {
                    "coordination_url": params.coordination_url,
                    "relay_url": params.relay_url,
                    "failover_coordination_urls": params.failover_coordination_urls,
                    "failover_relay_urls": params.failover_relay_urls,
                },
                "network_id": params.network_id,
                "node_name": params.node_name,
                "data_dir": "/usr/local/var/lib/skein-agent",
                "ca_file": "/usr/local/etc/skein-agent/ca.crt",
                "capabilities": ["ipv4", "quic", "udp", "tcp-fallback", "tun", "hole-punch"],
                "direct_mode": DirectMode::Auto,
                "service_proxies": params.service_proxies,
            });
            let config_text = serde_json::to_string_pretty(&config_json).unwrap_or_default();
            let plist = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>com.skein.agent</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>/usr/local/bin/skein-agent</string>\n    <string>run</string>\n    <string>--config</string>\n    <string>/usr/local/etc/skein-agent/config.json</string>\n  </array>\n  <key>RunAtLoad</key><true/>\n  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n  <key>StandardErrorPath</key><string>/usr/local/var/log/skein-agent.err.log</string>\n</dict>\n</plist>\n".to_owned();
            let install = format!(
                "set -euo pipefail\nsudo install -d -m 0755 /usr/local/etc/skein-agent /usr/local/var/lib/skein-agent /usr/local/var/log\nsudo install -m 0755 {binary_shell} /usr/local/bin/skein-agent\nsudo tee /usr/local/etc/skein-agent/ca.crt >/dev/null <<'SKEIN_CA_EOF'\n{ca_pem}\nSKEIN_CA_EOF\nsudo tee /usr/local/etc/skein-agent/config.json >/dev/null <<'SKEIN_CFG_EOF'\n{config_text}\nSKEIN_CFG_EOF\nsudo tee /Library/LaunchDaemons/com.skein.agent.plist >/dev/null <<'SKEIN_PLIST_EOF'\n{plist}SKEIN_PLIST_EOF\nsudo env SKEIN_ENROLL_TOKEN={token} /usr/local/bin/skein-agent enroll --config /usr/local/etc/skein-agent/config.json\nsudo launchctl bootstrap system /Library/LaunchDaemons/com.skein.agent.plist\n"
            );
            let uninstall = "sudo launchctl bootout system /Library/LaunchDaemons/com.skein.agent.plist || true\nsudo rm -f /Library/LaunchDaemons/com.skein.agent.plist /usr/local/bin/skein-agent\nsudo rm -rf /usr/local/etc/skein-agent /usr/local/var/lib/skein-agent\n".to_owned();
            Ok(NodeInstallCommandResult {
                platform,
                install_command: install,
                service_unit: plist,
                uninstall_command: uninstall,
                notes,
            })
        }
        "windows" => {
            let config_json = json!({
                "server": {
                    "coordination_url": params.coordination_url,
                    "relay_url": params.relay_url,
                    "failover_coordination_urls": params.failover_coordination_urls,
                    "failover_relay_urls": params.failover_relay_urls,
                },
                "network_id": params.network_id,
                "node_name": params.node_name,
                "data_dir": "C:\\ProgramData\\Skein\\Agent",
                "ca_file": "C:\\ProgramData\\Skein\\Agent\\ca.crt",
                "capabilities": ["ipv4", "quic", "udp", "tcp-fallback", "tun", "hole-punch"],
                "direct_mode": DirectMode::Auto,
                "service_proxies": params.service_proxies,
            });
            let config_text = serde_json::to_string_pretty(&config_json).unwrap_or_default();
            let service_unit = format!(
                "$ErrorActionPreference='Stop'\nNew-Item -ItemType Directory -Force 'C:\\ProgramData\\Skein\\Agent' | Out-Null\nCopy-Item -Force '{binary}' 'C:\\Program Files\\Skein\\skein-agent.exe'\nSet-Content -Encoding UTF8 'C:\\ProgramData\\Skein\\Agent\\ca.crt' @'\n{ca_pem}\n'@\nSet-Content -Encoding UTF8 'C:\\ProgramData\\Skein\\Agent\\config.json' @'\n{config_text}\n'@\n$env:SKEIN_ENROLL_TOKEN='{token}'\n& 'C:\\Program Files\\Skein\\skein-agent.exe' enroll --config 'C:\\ProgramData\\Skein\\Agent\\config.json'\nsc.exe create SkeinAgent binPath= '\"C:\\Program Files\\Skein\\skein-agent.exe\" run --config \"C:\\ProgramData\\Skein\\Agent\\config.json\"' start= auto DisplayName= 'Skein Virtual-LAN Node Agent'\nsc.exe start SkeinAgent\n"
            );
            let uninstall = "sc.exe stop SkeinAgent; sc.exe delete SkeinAgent\nRemove-Item -Recurse -Force 'C:\\ProgramData\\Skein\\Agent','C:\\Program Files\\Skein\\skein-agent.exe' -ErrorAction SilentlyContinue\n".to_owned();
            Ok(NodeInstallCommandResult {
                platform,
                install_command: service_unit.clone(),
                service_unit,
                uninstall_command: uninstall,
                notes,
            })
        }
        other => Err(SkeinError::validation(format!(
            "unsupported install platform `{other}`; expected linux, macos, or windows"
        ))),
    }
}

pub fn agent_config_from_params(
    params: &NodeInstallCommandParams,
    data_dir: &std::path::Path,
    ca_file: Option<String>,
    direct_mode: DirectMode,
) -> AgentConfig {
    AgentConfig {
        server: ServerEndpoints {
            coordination_url: params.coordination_url.clone(),
            relay_url: params.relay_url.clone(),
            failover_coordination_urls: params.failover_coordination_urls.clone(),
            failover_relay_urls: params.failover_relay_urls.clone(),
        },
        network_id: params.network_id.clone(),
        node_name: params.node_name.clone(),
        data_dir: Some(data_dir.display().to_string()),
        capabilities: vec![
            "ipv4".to_owned(),
            "quic".to_owned(),
            "udp".to_owned(),
            "tcp-fallback".to_owned(),
            "tun".to_owned(),
            "hole-punch".to_owned(),
        ],
        ca_file,
        interface_name: None,
        listen_port: None,
        direct_mode,
        service_proxies: params.service_proxies.clone(),
    }
}

pub fn linux_systemd_user_unit(binary: &str, config_path: &str, enable_tun: bool) -> String {
    let capabilities = if enable_tun {
        "AmbientCapabilities=CAP_NET_ADMIN\nCapabilityBoundingSet=CAP_NET_ADMIN\n"
    } else {
        ""
    };
    format!(
        "[Unit]\nDescription=Skein Virtual-LAN Node Agent\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart={binary} run --config {config_path}\nRestart=on-failure\nRestartSec=3\n{capabilities}\n[Install]\nWantedBy=default.target\n"
    )
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub struct AgentRunCommand<'a> {
    pub platform: &'a str,
    pub executable: &'a str,
    pub server: &'a str,
    pub relay: Option<&'a str>,
    pub failover_coordination_urls: &'a [String],
    pub failover_relay_urls: &'a [String],
    pub network_id: &'a str,
    pub node_name: &'a str,
    /// Omit when `token_stdin` is used (remote SSH deployment).
    pub token: Option<&'a str>,
    pub token_stdin: bool,
    pub ca_pem: &'a str,
    pub direct_mode: DirectMode,
    pub enable_tun: bool,
    pub service_proxies: &'a [LoopbackServiceProxy],
    pub data_dir: Option<&'a str>,
    pub background: bool,
}

fn double_quote(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

/// Render the copyable single-binary start command. The enrollment token is
/// deliberately embedded in this command (returned once) and must never be
/// written to daemon storage, audit records, or logs.
pub fn render_agent_run_command(spec: &AgentRunCommand<'_>) -> SkeinResult<String> {
    let ca_base64 = base64::engine::general_purpose::STANDARD.encode(spec.ca_pem.as_bytes());
    let mut parts = vec![
        quote_executable(spec.platform, spec.executable),
        "run".to_owned(),
    ];
    push_pair(&mut parts, spec.platform, "--server", spec.server);
    if let Some(relay) = spec.relay.filter(|value| !value.trim().is_empty()) {
        push_pair(&mut parts, spec.platform, "--relay", relay.trim());
    }
    for url in spec.failover_coordination_urls {
        push_pair(
            &mut parts,
            spec.platform,
            "--failover-coordination-url",
            url.trim(),
        );
    }
    for url in spec.failover_relay_urls {
        push_pair(
            &mut parts,
            spec.platform,
            "--failover-relay-url",
            url.trim(),
        );
    }
    push_pair(&mut parts, spec.platform, "--network-id", spec.network_id);
    push_pair(&mut parts, spec.platform, "--node-name", spec.node_name);
    if spec.token_stdin {
        parts.push("--token-stdin".to_owned());
    } else if let Some(token) = spec.token {
        push_pair(&mut parts, spec.platform, "--token", token);
    }
    push_pair(&mut parts, spec.platform, "--ca-pem-base64", &ca_base64);
    if let Some(data_dir) = spec.data_dir.filter(|value| !value.trim().is_empty()) {
        push_pair(&mut parts, spec.platform, "--data-dir", data_dir.trim());
    }
    if !spec.enable_tun {
        parts.push("--no-tun".to_owned());
    }
    if spec.direct_mode == DirectMode::RelayOnly {
        parts.push("--relay-only".to_owned());
    }
    for proxy in spec.service_proxies {
        push_pair(
            &mut parts,
            spec.platform,
            "--service-proxy",
            &proxy.to_string(),
        );
    }
    if spec.background {
        parts.push("--background".to_owned());
    }
    Ok(parts.join(" "))
}

fn push_pair(parts: &mut Vec<String>, platform: &str, flag: &str, value: &str) {
    parts.push(flag.to_owned());
    parts.push(quote_arg(platform, value));
}

fn quote_arg(platform: &str, value: &str) -> String {
    if platform == "windows" {
        double_quote(value)
    } else {
        shell_quote(value)
    }
}

fn quote_executable(platform: &str, executable: &str) -> String {
    if platform == "windows" {
        if executable.chars().any(char::is_whitespace) {
            format!("& {}", double_quote(executable))
        } else {
            executable.to_owned()
        }
    } else if executable
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ':' | '~'))
    {
        executable.to_owned()
    } else {
        shell_quote(executable)
    }
}

#[cfg(test)]
mod run_command_tests {
    use super::*;

    fn spec<'a>(
        platform: &'a str,
        executable: &'a str,
        ca_pem: &'a str,
        proxies: &'a [LoopbackServiceProxy],
    ) -> AgentRunCommand<'a> {
        AgentRunCommand {
            platform,
            executable,
            server: "quic://coordination.example:7443",
            relay: Some("quic://relay.example:7444"),
            failover_coordination_urls: &[],
            failover_relay_urls: &[],
            network_id: "net_00000000000000000000000000000001",
            node_name: "office-pc",
            token: Some("skein_enroll_one_time"),
            token_stdin: false,
            ca_pem,
            direct_mode: DirectMode::Auto,
            enable_tun: true,
            service_proxies: proxies,
            data_dir: None,
            background: true,
        }
    }

    #[test]
    fn windows_command_is_single_binary_with_background_flag() {
        let proxies = vec![LoopbackServiceProxy {
            protocol: skein_types::ForwardProtocol::Tcp,
            virtual_port: 8080,
            loopback_port: 3000,
            enabled: true,
        }];
        let command =
            render_agent_run_command(&spec("windows", r".\skein-agent.exe", "CA-PEM", &proxies))
                .unwrap();
        assert!(command.starts_with(r".\skein-agent.exe run "));
        assert!(command.contains(r#"--server "quic://coordination.example:7443""#));
        assert!(command.contains(r#"--token "skein_enroll_one_time""#));
        assert!(command.contains("--ca-pem-base64 "));
        assert!(command.contains(r#"--service-proxy "tcp:8080=3000""#));
        assert!(command.ends_with("--background"));
        assert!(!command.contains("config.json"));
    }

    #[test]
    fn linux_command_uses_posix_quotes_and_omits_tun_when_disabled() {
        let mut command_spec = spec("linux", "./skein-agent", "CA-PEM", &[]);
        command_spec.enable_tun = false;
        command_spec.direct_mode = DirectMode::RelayOnly;
        let command = render_agent_run_command(&command_spec).unwrap();
        assert!(command.starts_with("./skein-agent run "));
        assert!(command.contains("--no-tun"));
        assert!(command.contains("--relay-only"));
        assert!(command.ends_with("--background"));
        assert!(command.contains("'skein_enroll_one_time'"));
    }

    #[test]
    fn token_stdin_command_never_embeds_token_text() {
        let mut command_spec = spec("linux", "/usr/local/bin/skein-agent", "CA-PEM", &[]);
        command_spec.token = None;
        command_spec.token_stdin = true;
        command_spec.data_dir = Some("/var/lib/skein-agent");
        let command = render_agent_run_command(&command_spec).unwrap();
        assert!(command.contains("--token-stdin"));
        assert!(!command.contains("skein_enroll"));
        assert!(command.contains("--data-dir '/var/lib/skein-agent'"));
    }
}
