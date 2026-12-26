//! Generates explicit, administrator-facing install commands and service
//! definitions for the regular Vela node Agent. No hidden persistence or
//! command-and-control behavior is generated.

use serde_json::json;
use vela_types::{
    AgentConfig, DirectMode, NodeInstallCommandParams, NodeInstallCommandResult, ServerEndpoints,
    VelaError, VelaResult, validate_service_proxies,
};

pub fn render_install_command(
    params: &NodeInstallCommandParams,
    ca_pem: &str,
    service_mode: &str,
) -> VelaResult<NodeInstallCommandResult> {
    validate_service_proxies(&params.service_proxies)?;
    let platform = params
        .platform
        .clone()
        .unwrap_or_else(|| std::env::consts::OS.to_owned());
    let binary = params
        .agent_binary_path
        .clone()
        .unwrap_or_else(|| "vela-agent".to_owned());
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
                "$HOME/.local/share/vela-agent"
            } else {
                "/var/lib/vela-agent"
            };
            let cfg_dir = if service_mode == "user" {
                "$HOME/.config/vela-agent"
            } else {
                "/etc/vela-agent"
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
                let unit = "[Unit]\nDescription=Vela Virtual-LAN Node Agent\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart=%h/.local/bin/vela-agent run --config %h/.config/vela-agent/config.json\nRestart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n".to_owned();
                let install = format!(
                    "set -euo pipefail\nmkdir -p ~/.local/bin ~/.config/vela-agent ~/.local/share/vela-agent\ninstall -m 0755 {binary_shell} ~/.local/bin/vela-agent\ncat > ~/.config/vela-agent/ca.crt <<'VELA_CA_EOF'\n{ca_pem}\nVELA_CA_EOF\ncat > ~/.config/vela-agent/config.json <<'VELA_CFG_EOF'\n{config_text}\nVELA_CFG_EOF\nmkdir -p ~/.config/systemd/user\ncat > ~/.config/systemd/user/vela-agent.service <<'VELA_UNIT_EOF'\n{unit}VELA_UNIT_EOF\nVELA_ENROLL_TOKEN={token} ~/.local/bin/vela-agent enroll --config ~/.config/vela-agent/config.json\nsystemctl --user daemon-reload\nsystemctl --user enable --now vela-agent\n"
                );
                let uninstall = "systemctl --user disable --now vela-agent || true\nrm -f ~/.config/systemd/user/vela-agent.service ~/.local/bin/vela-agent\nrm -rf ~/.config/vela-agent ~/.local/share/vela-agent\nsystemctl --user daemon-reload || true\n".to_owned();
                return Ok(NodeInstallCommandResult {
                    platform,
                    install_command: install,
                    service_unit: unit,
                    uninstall_command: uninstall,
                    notes,
                });
            }
            let unit = "[Unit]\nDescription=Vela Virtual-LAN Node Agent\nWants=network-online.target\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart=/usr/local/bin/vela-agent run --config /etc/vela-agent/config.json\nRestart=on-failure\nRestartSec=3\nNoNewPrivileges=true\nAmbientCapabilities=CAP_NET_ADMIN\nCapabilityBoundingSet=CAP_NET_ADMIN\nProtectSystem=strict\nProtectHome=true\nReadWritePaths=/var/lib/vela-agent\nPrivateTmp=true\n\n[Install]\nWantedBy=multi-user.target\n".to_owned();
            let install = format!(
                "set -euo pipefail\nsudo install -d -m 0755 /etc/vela-agent /var/lib/vela-agent\nsudo install -m 0755 {binary_shell} /usr/local/bin/vela-agent\nsudo tee /etc/vela-agent/ca.crt >/dev/null <<'VELA_CA_EOF'\n{ca_pem}\nVELA_CA_EOF\nsudo tee /etc/vela-agent/config.json >/dev/null <<'VELA_CFG_EOF'\n{config_text}\nVELA_CFG_EOF\nsudo tee /etc/systemd/system/vela-agent.service >/dev/null <<'VELA_UNIT_EOF'\n{unit}VELA_UNIT_EOF\nsudo env VELA_ENROLL_TOKEN={token} /usr/local/bin/vela-agent enroll --config /etc/vela-agent/config.json\nsudo systemctl daemon-reload\nsudo systemctl enable --now vela-agent\n"
            );
            let uninstall = "sudo systemctl disable --now vela-agent || true\nsudo rm -f /etc/systemd/system/vela-agent.service /usr/local/bin/vela-agent\nsudo rm -rf /etc/vela-agent /var/lib/vela-agent\nsudo systemctl daemon-reload || true\n".to_owned();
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
                "data_dir": "/usr/local/var/lib/vela-agent",
                "ca_file": "/usr/local/etc/vela-agent/ca.crt",
                "capabilities": ["ipv4", "quic", "udp", "tcp-fallback", "tun", "hole-punch"],
                "direct_mode": DirectMode::Auto,
                "service_proxies": params.service_proxies,
            });
            let config_text = serde_json::to_string_pretty(&config_json).unwrap_or_default();
            let plist = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>com.vela.agent</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>/usr/local/bin/vela-agent</string>\n    <string>run</string>\n    <string>--config</string>\n    <string>/usr/local/etc/vela-agent/config.json</string>\n  </array>\n  <key>RunAtLoad</key><true/>\n  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n  <key>StandardErrorPath</key><string>/usr/local/var/log/vela-agent.err.log</string>\n</dict>\n</plist>\n".to_owned();
            let install = format!(
                "set -euo pipefail\nsudo install -d -m 0755 /usr/local/etc/vela-agent /usr/local/var/lib/vela-agent /usr/local/var/log\nsudo install -m 0755 {binary_shell} /usr/local/bin/vela-agent\nsudo tee /usr/local/etc/vela-agent/ca.crt >/dev/null <<'VELA_CA_EOF'\n{ca_pem}\nVELA_CA_EOF\nsudo tee /usr/local/etc/vela-agent/config.json >/dev/null <<'VELA_CFG_EOF'\n{config_text}\nVELA_CFG_EOF\nsudo tee /Library/LaunchDaemons/com.vela.agent.plist >/dev/null <<'VELA_PLIST_EOF'\n{plist}VELA_PLIST_EOF\nsudo env VELA_ENROLL_TOKEN={token} /usr/local/bin/vela-agent enroll --config /usr/local/etc/vela-agent/config.json\nsudo launchctl bootstrap system /Library/LaunchDaemons/com.vela.agent.plist\n"
            );
            let uninstall = "sudo launchctl bootout system /Library/LaunchDaemons/com.vela.agent.plist || true\nsudo rm -f /Library/LaunchDaemons/com.vela.agent.plist /usr/local/bin/vela-agent\nsudo rm -rf /usr/local/etc/vela-agent /usr/local/var/lib/vela-agent\n".to_owned();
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
                "data_dir": "C:\\ProgramData\\Vela\\Agent",
                "ca_file": "C:\\ProgramData\\Vela\\Agent\\ca.crt",
                "capabilities": ["ipv4", "quic", "udp", "tcp-fallback", "tun", "hole-punch"],
                "direct_mode": DirectMode::Auto,
                "service_proxies": params.service_proxies,
            });
            let config_text = serde_json::to_string_pretty(&config_json).unwrap_or_default();
            let service_unit = format!(
                "$ErrorActionPreference='Stop'\nNew-Item -ItemType Directory -Force 'C:\\ProgramData\\Vela\\Agent' | Out-Null\nCopy-Item -Force '{binary}' 'C:\\Program Files\\Vela\\vela-agent.exe'\nSet-Content -Encoding UTF8 'C:\\ProgramData\\Vela\\Agent\\ca.crt' @'\n{ca_pem}\n'@\nSet-Content -Encoding UTF8 'C:\\ProgramData\\Vela\\Agent\\config.json' @'\n{config_text}\n'@\n$env:VELA_ENROLL_TOKEN='{token}'\n& 'C:\\Program Files\\Vela\\vela-agent.exe' enroll --config 'C:\\ProgramData\\Vela\\Agent\\config.json'\nsc.exe create VelaAgent binPath= '\"C:\\Program Files\\Vela\\vela-agent.exe\" run --config \"C:\\ProgramData\\Vela\\Agent\\config.json\"' start= auto DisplayName= 'Vela Virtual-LAN Node Agent'\nsc.exe start VelaAgent\n"
            );
            let uninstall = "sc.exe stop VelaAgent; sc.exe delete VelaAgent\nRemove-Item -Recurse -Force 'C:\\ProgramData\\Vela\\Agent','C:\\Program Files\\Vela\\vela-agent.exe' -ErrorAction SilentlyContinue\n".to_owned();
            Ok(NodeInstallCommandResult {
                platform,
                install_command: service_unit.clone(),
                service_unit,
                uninstall_command: uninstall,
                notes,
            })
        }
        other => Err(VelaError::validation(format!(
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
        "[Unit]\nDescription=Vela Virtual-LAN Node Agent\nAfter=network-online.target\n\n[Service]\nType=simple\nExecStart={binary} run --config {config_path}\nRestart=on-failure\nRestartSec=3\n{capabilities}\n[Install]\nWantedBy=default.target\n"
    )
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
