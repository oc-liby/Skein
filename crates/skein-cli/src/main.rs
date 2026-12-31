//! `skein` CLI: a thin, structured client of the running daemon's local IPC.

mod ansi;
mod cli;
mod host_ref;
mod render;

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Parser;
use serde_json::{Map, Value, json};
use skein_ipc::{AppPaths, IpcClient};
use skein_types::{
    AuditList, BatchResult, CredentialBundle, ErrorCode, EventEnvelope, EventReplayParams,
    EventReplayResult, ExecResult, ForwardView, Group, Host, HostExportDocument,
    LoopbackServiceProxy, Operation, OperationStatus, Request, RequestId, Response, ResponseMeta,
    ServiceSpec, SftpEntryType, SftpListResult, SftpTransferResult, SkeinError, SkeinResult,
    rpc::methods,
    validate_service_proxies,
    version::{IPC_PROTOCOL_MAX, MAX_SFTP_LIST_LIMIT, VERSION},
};
use tokio::sync::broadcast;

use crate::cli::{
    AdminEndpointArgs, AuditCommand, AuditFilterArgs, BatchArgs, Cli, Command, CredentialCommand,
    EnrollmentTokenArgs, EventsArgs, ExecArgs, ForwardCommand, ForwardCreateArgs,
    ForwardUpdateArgs, GroupCommand, HostCommand, HostCreateArgs, HostExportArgs, HostUpdateArgs,
    NetworkCommand, NetworkGroupCommand, NetworkTokenCommand, NodeCommand, OperationCommand,
    ServiceCommand, ServiceCreateArgs, ServiceUpdateArgs, SessionCommand, SessionOpenArgs,
    SessionReadArgs, SessionResizeArgs, SessionSendArgs, SettingsCommand, SftpCommand, SftpGetArgs,
    SftpListArgs, SftpPutArgs, TransferVerifyArg, VipCommand,
};
use crate::host_ref::HostResolver;
use crate::render::{OutputShape, print_json, print_operation, render_response};

const MAX_LOCAL_TIMEOUT_MS: u64 = 600_000;

enum Prepared {
    Single {
        request: Request,
        shape: OutputShape,
        timeout_ms: Option<u64>,
    },
    OperationStart {
        request: Request,
        wait: bool,
        wait_timeout_ms: u64,
        immediate_shape: OutputShape,
        exec_exit: bool,
        quiet: bool,
    },
    OperationWait {
        request: Request,
        wait_timeout_ms: u64,
    },
    HostExport {
        request: Request,
        output: Option<String>,
    },
    CredentialExport {
        request: Request,
        output: Option<String>,
    },
    SessionRead {
        request: Request,
        strip_ansi: bool,
    },
}

#[tokio::main]
async fn main() {
    let args = cli::normalize_legacy_ipc_timeout_args(std::env::args_os().collect());
    let cli = Cli::parse_from(args);
    let exit_code = run(cli).await;
    std::process::exit(exit_code);
}

async fn run(cli: Cli) -> i32 {
    if cli.timeout_ms == 0 || cli.timeout_ms > MAX_LOCAL_TIMEOUT_MS {
        return emit_local_error(
            &cli,
            SkeinError::validation(format!(
                "--ipc-timeout-ms/--timeout-ms must be between 1 and {MAX_LOCAL_TIMEOUT_MS}"
            )),
        );
    }
    let paths = match AppPaths::resolve_client(cli.data_dir.as_deref(), cli.ipc.as_deref()) {
        Ok(paths) => paths,
        Err(error) => return emit_local_error(&cli, error),
    };
    let endpoint = paths.endpoint.display();
    let client = match IpcClient::connect(&paths, format!("skein-cli/{VERSION}")).await {
        Ok(client) => client,
        Err(error) => return emit_local_error(&cli, error),
    };

    match &cli.command {
        Command::Status => run_status(&cli, &client, &endpoint).await,
        Command::Events(args) => run_events(&cli, &client, args).await,
        Command::Batch(args) => run_batch(&cli, &client, args).await,
        Command::Exec(args) if !args.hosts.is_empty() => run_multi_exec(&cli, &client, args).await,
        Command::Operation(args) => match &args.command {
            OperationCommand::Logs { id } => run_operation_logs(&cli, &client, id).await,
            _ => {
                let prepared = match prepare(&cli, &client).await {
                    Ok(prepared) => prepared,
                    Err(error) => return emit_local_error(&cli, error),
                };
                run_prepared(&cli, &client, &endpoint, Ok(prepared)).await
            }
        },
        Command::Sftp(args) => match &args.command {
            SftpCommand::Put(put) if put.recursive => {
                run_recursive_sftp_put(&cli, &client, put).await
            }
            SftpCommand::Get(get) if get.recursive => {
                run_recursive_sftp_get(&cli, &client, get).await
            }
            _ => {
                let prepared = match prepare(&cli, &client).await {
                    Ok(prepared) => prepared,
                    Err(error) => return emit_local_error(&cli, error),
                };
                run_prepared(&cli, &client, &endpoint, Ok(prepared)).await
            }
        },
        Command::Audit(args) => match &args.command {
            AuditCommand::Export {
                filter,
                output,
                limit,
            } => run_audit_export(&cli, &client, filter, output.as_deref(), *limit).await,
            AuditCommand::List { .. } => {
                run_prepared(&cli, &client, &endpoint, prepare(&cli, &client).await).await
            }
        },
        Command::Host(host) if matches!(&host.command, HostCommand::Export(_)) => {
            run_prepared(&cli, &client, &endpoint, prepare(&cli, &client).await).await
        }
        _ => {
            let prepared = match prepare(&cli, &client).await {
                Ok(prepared) => prepared,
                Err(error) => return emit_local_error(&cli, error),
            };
            run_prepared(&cli, &client, &endpoint, Ok(prepared)).await
        }
    }
}

async fn run_prepared(
    cli: &Cli,
    client: &IpcClient,
    endpoint: &str,
    prepared: SkeinResult<Prepared>,
) -> i32 {
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return emit_local_error(cli, error),
    };
    match prepared {
        Prepared::Single {
            request,
            shape,
            timeout_ms,
        } => {
            let timeout = Duration::from_millis(timeout_ms.unwrap_or(cli.timeout_ms));
            match client.call_raw(request, timeout).await {
                Ok(mut response) => {
                    if response.ok
                        && matches!(shape, OutputShape::Health)
                        && let Some(object) =
                            response.result.as_mut().and_then(Value::as_object_mut)
                    {
                        object.insert("endpoint".to_owned(), json!(endpoint));
                    }
                    render_response(&response, shape, cli.json)
                }
                Err(error) => emit_local_error(cli, error),
            }
        }
        Prepared::OperationStart {
            request,
            wait,
            wait_timeout_ms,
            immediate_shape,
            exec_exit,
            quiet,
        } => {
            let timeout = Duration::from_millis(cli.timeout_ms);
            let response = match client.call_raw(request, timeout).await {
                Ok(response) => response,
                Err(error) => return emit_local_error(cli, error),
            };
            if !response.ok || !wait || cli.dry_run {
                return render_response(&response, immediate_shape, cli.json);
            }
            let operation_id = match response.operation_id.clone().or_else(|| {
                response
                    .result
                    .as_ref()
                    .and_then(|value| value.get("id"))
                    .and_then(Value::as_str)
                    .and_then(|value| skein_types::OperationId::parse(value).ok())
            }) {
                Some(id) => id,
                None => {
                    return emit_local_error(
                        cli,
                        SkeinError::internal("daemon did not return an operation_id"),
                    );
                }
            };
            let wait_request = Request::new(
                methods::OPERATION_WAIT,
                json!({ "id": operation_id, "timeout_ms": wait_timeout_ms }),
            );
            match client
                .call_raw(wait_request, wait_ipc_timeout(cli, wait_timeout_ms))
                .await
            {
                Ok(mut wait_response) => {
                    wait_response.meta.idempotent_replay |= response.meta.idempotent_replay;
                    if quiet {
                        return render_quiet_exec_response(cli, &wait_response);
                    }
                    let rendered =
                        render_response(&wait_response, OutputShape::Operation, cli.json);
                    if exec_exit {
                        return exec_exit_code_for_response(&wait_response).unwrap_or(rendered);
                    }
                    rendered
                }
                Err(error) => emit_local_error(cli, error),
            }
        }
        Prepared::OperationWait {
            request,
            wait_timeout_ms,
        } => match client
            .call_raw(request, wait_ipc_timeout(cli, wait_timeout_ms))
            .await
        {
            Ok(response) => render_response(&response, OutputShape::Operation, cli.json),
            Err(error) => emit_local_error(cli, error),
        },
        Prepared::SessionRead {
            request,
            strip_ansi,
        } => {
            let timeout = Duration::from_millis(cli.timeout_ms);
            match client.call_raw(request, timeout).await {
                Ok(mut response) => {
                    if strip_ansi {
                        strip_session_read_ansi(&mut response);
                    }
                    render_response(&response, OutputShape::SessionRead, cli.json)
                }
                Err(error) => emit_local_error(cli, error),
            }
        }
        Prepared::HostExport { request, output } => {
            let timeout = Duration::from_millis(cli.timeout_ms);
            let response = match client.call_raw(request, timeout).await {
                Ok(response) => response,
                Err(error) => return emit_local_error(cli, error),
            };
            if !response.ok || response.meta.dry_run || cli.dry_run {
                return render_response(&response, OutputShape::Pretty, cli.json);
            }
            let Some(output) = output else {
                return render_response(&response, OutputShape::Pretty, cli.json);
            };
            let Some(result) = response.result else {
                return emit_local_error(
                    cli,
                    SkeinError::internal("host.export returned no result"),
                );
            };
            let document: HostExportDocument = match serde_json::from_value(result) {
                Ok(document) => document,
                Err(error) => {
                    return emit_local_error(
                        cli,
                        SkeinError::internal(format!("invalid host.export result: {error}")),
                    );
                }
            };
            let text = match serde_json::to_string_pretty(&document) {
                Ok(text) => text,
                Err(error) => {
                    return emit_local_error(
                        cli,
                        SkeinError::internal(format!("serialize host export: {error}")),
                    );
                }
            };
            match write_output(Some(output.as_str()), &format!("{text}\n")) {
                Ok(()) => 0,
                Err(error) => emit_local_error(cli, error),
            }
        }
        Prepared::CredentialExport { request, output } => {
            let timeout = Duration::from_millis(cli.timeout_ms);
            let response = match client.call_raw(request, timeout).await {
                Ok(response) => response,
                Err(error) => return emit_local_error(cli, error),
            };
            if !response.ok || response.meta.dry_run || cli.dry_run {
                return render_response(&response, OutputShape::Pretty, cli.json);
            }
            let Some(output) = output else {
                return render_response(&response, OutputShape::Pretty, cli.json);
            };
            let Some(result) = response.result else {
                return emit_local_error(
                    cli,
                    SkeinError::internal("credential.export returned no result"),
                );
            };
            let bundle: CredentialBundle = match serde_json::from_value(result) {
                Ok(bundle) => bundle,
                Err(error) => {
                    return emit_local_error(
                        cli,
                        SkeinError::internal(format!("invalid credential.export result: {error}")),
                    );
                }
            };
            let text = match serde_json::to_string_pretty(&bundle) {
                Ok(text) => text,
                Err(error) => {
                    return emit_local_error(
                        cli,
                        SkeinError::internal(format!("serialize credential bundle: {error}")),
                    );
                }
            };
            match write_output(Some(output.as_str()), &format!("{text}\n")) {
                Ok(()) => 0,
                Err(error) => emit_local_error(cli, error),
            }
        }
    }
}

fn exec_exit_code_for_response(response: &Response) -> Option<i32> {
    if !response.ok {
        return None;
    }
    let operation: Operation = serde_json::from_value(response.result.clone()?).ok()?;
    Some(exec_exit_code_for_operation(&operation))
}

fn exec_exit_code_for_operation(operation: &Operation) -> i32 {
    match operation.status {
        OperationStatus::Succeeded => {
            let Some(result) = operation.result.as_ref() else {
                return 0;
            };
            let Ok(exec) = serde_json::from_value::<ExecResult>(result.clone()) else {
                return 0;
            };
            match exec.exit_status {
                Some(0) => 0,
                Some(status) if status <= 255 => status as i32,
                Some(_) => 1,
                None if exec.signal.is_some() => 1,
                None => 0,
            }
        }
        OperationStatus::Failed => operation
            .error
            .as_ref()
            .map(|error| error.code.exit_code())
            .unwrap_or(1),
        OperationStatus::Cancelled => ErrorCode::Cancelled.exit_code(),
        OperationStatus::Interrupted => ErrorCode::Unavailable.exit_code(),
        OperationStatus::Queued | OperationStatus::Running => 0,
    }
}

fn render_quiet_exec_response(cli: &Cli, response: &Response) -> i32 {
    if !response.ok {
        return emit_local_error(
            cli,
            response.error.clone().unwrap_or_else(|| {
                SkeinError::internal("daemon returned an empty failure response")
            }),
        );
    }
    let Some(result) = response.result.clone() else {
        return emit_local_error(
            cli,
            SkeinError::internal("exec operation returned no result"),
        );
    };
    let operation: Operation = match serde_json::from_value(result) {
        Ok(operation) => operation,
        Err(error) => {
            return emit_local_error(
                cli,
                SkeinError::internal(format!("invalid exec operation result: {error}")),
            );
        }
    };
    if let Some(error) = &operation.error {
        eprintln!("error[{}]: {}", error.code, error.message);
        return operation
            .error
            .as_ref()
            .map(|error| error.code.exit_code())
            .unwrap_or(1);
    }
    if operation.status == OperationStatus::Cancelled {
        eprintln!(
            "operation {} was cancelled before producing output",
            operation.id
        );
        return ErrorCode::Cancelled.exit_code();
    }
    if operation.status == OperationStatus::Interrupted {
        eprintln!(
            "operation {} was interrupted before producing output",
            operation.id
        );
        return ErrorCode::Unavailable.exit_code();
    }
    let Some(exec_value) = operation.result.as_ref() else {
        return emit_local_error(
            cli,
            SkeinError::internal("exec operation finished without output"),
        );
    };
    let exec: ExecResult = match serde_json::from_value(exec_value.clone()) {
        Ok(exec) => exec,
        Err(error) => {
            return emit_local_error(
                cli,
                SkeinError::internal(format!("invalid exec result: {error}")),
            );
        }
    };
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = stdout
        .write_all(exec.stdout.as_bytes())
        .and_then(|_| stdout.flush())
    {
        return emit_local_error(
            cli,
            SkeinError::unavailable(format!("cannot write stdout: {error}")),
        );
    }
    drop(stdout);
    let mut stderr = std::io::stderr().lock();
    if let Err(error) = stderr
        .write_all(exec.stderr.as_bytes())
        .and_then(|_| stderr.flush())
    {
        return emit_local_error(
            cli,
            SkeinError::unavailable(format!("cannot write stderr: {error}")),
        );
    }
    exec_exit_code_for_operation(&operation)
}

fn strip_session_read_ansi(response: &mut Response) {
    if !response.ok {
        return;
    }
    let Some(Value::Object(object)) = response.result.as_mut() else {
        return;
    };
    let Some(data) = object.get("data").and_then(Value::as_str) else {
        return;
    };
    let stripped = ansi::strip_ansi(data);
    let bytes = stripped.len();
    object.insert("data".to_owned(), Value::String(stripped));
    object.insert("bytes".to_owned(), json!(bytes));
}

async fn run_status(cli: &Cli, client: &IpcClient, endpoint: &str) -> i32 {
    let timeout = Duration::from_millis(cli.timeout_ms);
    let mut health = match client
        .call_raw(Request::new(methods::SYSTEM_HEALTH, json!({})), timeout)
        .await
    {
        Ok(response) => response,
        Err(error) => return emit_local_error(cli, error),
    };
    if !health.ok {
        return emit_local_error(
            cli,
            health
                .error
                .take()
                .unwrap_or_else(|| SkeinError::internal("system.health failed")),
        );
    }
    if let Some(object) = health.result.as_mut().and_then(Value::as_object_mut) {
        object.insert("endpoint".to_owned(), json!(endpoint));
    }
    let hosts = match client
        .call_raw(
            Request::new(methods::HOST_LIST, json!({ "limit": 1, "offset": 0 })),
            timeout,
        )
        .await
    {
        Ok(response) if response.ok => response,
        Ok(response) => {
            return emit_local_error(
                cli,
                response
                    .error
                    .unwrap_or_else(|| SkeinError::internal("host.list failed")),
            );
        }
        Err(error) => return emit_local_error(cli, error),
    };
    let hosts_total = hosts
        .result
        .as_ref()
        .and_then(|value| value.get("total"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let sessions = match client
        .call_raw(Request::new(methods::SESSION_LIST, json!({})), timeout)
        .await
    {
        Ok(response) if response.ok => response,
        Ok(response) => {
            return emit_local_error(
                cli,
                response
                    .error
                    .unwrap_or_else(|| SkeinError::internal("session.list failed")),
            );
        }
        Err(error) => return emit_local_error(cli, error),
    };
    let session_items = sessions
        .result
        .as_ref()
        .and_then(|value| value.get("items"))
        .and_then(Value::as_array);
    let sessions_total = session_items.map_or(0, Vec::len);
    let sessions_connected = session_items.map_or(0, |items| {
        items
            .iter()
            .filter(|item| item.get("status").and_then(Value::as_str) == Some("connected"))
            .count()
    });
    if cli.json {
        if let Some(object) = health.result.as_mut().and_then(Value::as_object_mut) {
            object.insert("hosts_total".to_owned(), json!(hosts_total));
            object.insert("sessions_total".to_owned(), json!(sessions_total));
            object.insert("sessions_connected".to_owned(), json!(sessions_connected));
        }
        print_json(&health);
        return 0;
    }
    let _ = render_response(&health, OutputShape::Health, false);
    println!("Hosts: {hosts_total}");
    println!("Sessions: {sessions_total} (connected: {sessions_connected})");
    0
}

async fn run_operation_logs(cli: &Cli, client: &IpcClient, id: &str) -> i32 {
    let timeout = Duration::from_millis(cli.timeout_ms);
    let response = match client
        .call_raw(
            Request::new(methods::OPERATION_GET, json!({ "id": id })),
            timeout,
        )
        .await
    {
        Ok(response) => response,
        Err(error) => return emit_local_error(cli, error),
    };
    if !response.ok {
        return emit_local_error(
            cli,
            response
                .error
                .clone()
                .unwrap_or_else(|| SkeinError::internal("operation.get failed")),
        );
    }
    let operation: Operation = match response
        .result
        .clone()
        .ok_or_else(|| SkeinError::internal("operation.get returned no result"))
        .and_then(|value| {
            serde_json::from_value(value)
                .map_err(|error| SkeinError::internal(format!("invalid operation result: {error}")))
        }) {
        Ok(operation) => operation,
        Err(error) => return emit_local_error(cli, error),
    };
    if operation.kind != "exec" {
        return emit_local_error(
            cli,
            SkeinError::validation(format!(
                "operation {} has kind `{}`; logs are only available for exec operations",
                operation.id, operation.kind
            )),
        );
    }
    if cli.json {
        return render_response(&response, OutputShape::Operation, true);
    }
    if let Some(result) = &operation.result {
        let exec: ExecResult = match serde_json::from_value(result.clone()) {
            Ok(exec) => exec,
            Err(error) => {
                return emit_local_error(
                    cli,
                    SkeinError::internal(format!("invalid exec result: {error}")),
                );
            }
        };
        let mut stdout = std::io::stdout().lock();
        if let Err(error) = stdout
            .write_all(exec.stdout.as_bytes())
            .and_then(|_| stdout.flush())
        {
            return emit_local_error(
                cli,
                SkeinError::unavailable(format!("cannot write stdout: {error}")),
            );
        }
        drop(stdout);
        let mut stderr = std::io::stderr().lock();
        if let Err(error) = stderr
            .write_all(exec.stderr.as_bytes())
            .and_then(|_| stderr.flush())
        {
            return emit_local_error(
                cli,
                SkeinError::unavailable(format!("cannot write stderr: {error}")),
            );
        }
        return 0;
    }
    if !operation.status.is_terminal() {
        eprintln!(
            "operation {} is {}; exec output is captured only after completion",
            operation.id,
            operation.status.as_str()
        );
        return 0;
    }
    if let Some(error) = &operation.error {
        eprintln!("error[{}]: {}", error.code, error.message);
        return error.code.exit_code();
    }
    match operation.status {
        OperationStatus::Cancelled => {
            eprintln!(
                "operation {} was cancelled before producing output",
                operation.id
            );
            ErrorCode::Cancelled.exit_code()
        }
        OperationStatus::Interrupted => {
            eprintln!(
                "operation {} was interrupted before producing output",
                operation.id
            );
            ErrorCode::Unavailable.exit_code()
        }
        _ => {
            eprintln!("operation {} has no captured output", operation.id);
            0
        }
    }
}

struct MultiExecEntry {
    reference: String,
    host_id: String,
    operation_id: Option<String>,
    ok: bool,
    exit_code: Option<i32>,
    operation: Option<Value>,
    preview: Option<Value>,
    error: Option<SkeinError>,
}

impl MultiExecEntry {
    fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("host_ref".to_owned(), json!(self.reference));
        object.insert("host_id".to_owned(), json!(self.host_id));
        object.insert("ok".to_owned(), json!(self.ok));
        if let Some(operation_id) = &self.operation_id {
            object.insert("operation_id".to_owned(), json!(operation_id));
        }
        if let Some(exit_code) = self.exit_code {
            object.insert("exit_code".to_owned(), json!(exit_code));
        }
        if let Some(operation) = &self.operation {
            object.insert("operation".to_owned(), operation.clone());
        }
        if let Some(preview) = &self.preview {
            object.insert("preview".to_owned(), preview.clone());
        }
        if let Some(error) = &self.error {
            object.insert("error".to_owned(), json!(error));
        }
        Value::Object(object)
    }
}

async fn run_multi_exec(cli: &Cli, client: &IpcClient, args: &ExecArgs) -> i32 {
    let started_at = std::time::Instant::now();
    if args.quiet {
        return emit_local_error(
            cli,
            SkeinError::validation(
                "--quiet/--raw cannot be combined with --hosts; use one host per quiet exec",
            ),
        );
    }
    if cli.idempotency_key.is_some() {
        return emit_local_error(
            cli,
            SkeinError::validation(
                "--idempotency-key is not supported with --hosts; run one host per idempotent exec",
            ),
        );
    }
    if let Err(error) = validate_wait_timeout(args.wait_timeout_ms) {
        return emit_local_error(cli, error);
    }
    let command = match build_exec_command(args) {
        Ok(command) => command,
        Err(error) => return emit_local_error(cli, error),
    };
    let timeout = Duration::from_millis(cli.timeout_ms);
    let mut resolver = HostResolver::new(client, timeout);
    let mut targets: Vec<(String, String)> = Vec::new();
    for reference in &args.hosts {
        let resolved = match resolver.resolve_all(reference).await {
            Ok(resolved) => resolved,
            Err(error) => return emit_local_error(cli, error),
        };
        for host_id in resolved {
            if !targets.iter().any(|(_, existing)| existing == &host_id) {
                targets.push((reference.clone(), host_id));
            }
        }
    }
    if targets.is_empty() {
        return emit_local_error(
            cli,
            SkeinError::validation("--hosts did not resolve to any hosts"),
        );
    }
    let mut entries: Vec<MultiExecEntry> = targets
        .into_iter()
        .map(|(reference, host_id)| MultiExecEntry {
            reference,
            host_id,
            operation_id: None,
            ok: false,
            exit_code: None,
            operation: None,
            preview: None,
            error: None,
        })
        .collect();
    let mut pending_wait: Vec<(usize, String)> = Vec::new();
    for (index, entry) in entries.iter_mut().enumerate() {
        let mut params = Map::new();
        params.insert("host_id".to_owned(), json!(entry.host_id));
        insert_exec_options(&mut params, args, &command);
        let request = request_with_flags(cli, methods::EXEC_START, Value::Object(params));
        let response = match client.call_raw(request, timeout).await {
            Ok(response) => response,
            Err(error) => {
                entry.ok = false;
                entry.exit_code = Some(error.code.exit_code());
                entry.error = Some(error);
                continue;
            }
        };
        if !response.ok {
            let error = response
                .error
                .unwrap_or_else(|| SkeinError::internal("exec.start failed"));
            entry.ok = false;
            entry.exit_code = Some(error.code.exit_code());
            entry.error = Some(error);
            continue;
        }
        let operation_id = response
            .operation_id
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| {
                response
                    .result
                    .as_ref()
                    .and_then(|value| value.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        entry.operation_id = operation_id.clone();
        if cli.dry_run {
            entry.ok = true;
            entry.preview = response.result;
            continue;
        }
        entry.operation = response.result;
        if args.detach {
            entry.ok = true;
        } else if let Some(operation_id) = operation_id {
            pending_wait.push((index, operation_id));
        } else {
            entry.ok = false;
            entry.exit_code = Some(1);
            entry.error = Some(SkeinError::internal(
                "daemon did not return an operation_id",
            ));
        }
    }
    for (index, operation_id) in pending_wait {
        let wait_request = Request::new(
            methods::OPERATION_WAIT,
            json!({ "id": operation_id, "timeout_ms": args.wait_timeout_ms }),
        );
        let entry = &mut entries[index];
        let wait_response = match client
            .call_raw(wait_request, wait_ipc_timeout(cli, args.wait_timeout_ms))
            .await
        {
            Ok(response) => response,
            Err(error) => {
                entry.ok = false;
                entry.exit_code = Some(error.code.exit_code());
                entry.error = Some(error);
                continue;
            }
        };
        if !wait_response.ok {
            let error = wait_response
                .error
                .unwrap_or_else(|| SkeinError::internal("operation.wait failed"));
            entry.ok = false;
            entry.exit_code = Some(error.code.exit_code());
            entry.error = Some(error);
            continue;
        }
        entry.operation = wait_response.result;
        let Some(operation_value) = entry.operation.clone() else {
            entry.ok = false;
            entry.exit_code = Some(1);
            entry.error = Some(SkeinError::internal("operation.wait returned no result"));
            continue;
        };
        let operation: Operation = match serde_json::from_value(operation_value) {
            Ok(operation) => operation,
            Err(error) => {
                entry.ok = false;
                entry.exit_code = Some(1);
                entry.error = Some(SkeinError::internal(format!(
                    "invalid operation result: {error}"
                )));
                continue;
            }
        };
        let exit_code = exec_exit_code_for_operation(&operation);
        entry.exit_code = Some(exit_code);
        entry.ok = operation.status == OperationStatus::Succeeded && exit_code == 0;
        entry.error = operation.error.clone();
    }
    let overall_ok = entries.iter().all(|entry| entry.ok);
    let exit_code = entries
        .iter()
        .filter_map(|entry| entry.exit_code)
        .find(|code| *code != 0)
        .unwrap_or(0);
    if cli.json {
        let results: Vec<Value> = entries.iter().map(MultiExecEntry::to_json).collect();
        let response = Response::success(
            RequestId::new(),
            json!({ "ok": overall_ok, "results": results }),
            None,
            ResponseMeta {
                server_version: VERSION.to_owned(),
                protocol_version: IPC_PROTOCOL_MAX,
                duration_ms: started_at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                dry_run: cli.dry_run,
                idempotent_replay: false,
            },
        );
        print_json(&response);
        return exit_code;
    }
    for entry in &entries {
        println!("Host: {} ({})", entry.reference, entry.host_id);
        if let Some(operation_value) = &entry.operation {
            match serde_json::from_value::<Operation>(operation_value.clone()) {
                Ok(operation) => print_operation(&operation),
                Err(_) => println!(
                    "{}",
                    serde_json::to_string_pretty(operation_value)
                        .unwrap_or_else(|_| operation_value.to_string())
                ),
            }
        } else if let Some(preview) = &entry.preview {
            println!(
                "{}",
                serde_json::to_string_pretty(preview).unwrap_or_else(|_| preview.to_string())
            );
        } else if let Some(error) = &entry.error {
            println!("Error: [{}] {}", error.code, error.message);
        }
        println!();
    }
    exit_code
}

fn validate_recursive_sftp(cli: &Cli, no_wait: bool, wait_timeout_ms: u64) -> SkeinResult<()> {
    if cli.dry_run {
        return Err(SkeinError::validation(
            "recursive SFTP does not support --dry-run; run without it to inspect the directory tree",
        ));
    }
    if no_wait {
        return Err(SkeinError::validation(
            "recursive SFTP does not support --no-wait; use a single-file transfer for detached operations",
        ));
    }
    if cli.idempotency_key.is_some() {
        return Err(SkeinError::validation(
            "recursive SFTP does not support --idempotency-key because it starts one operation per file",
        ));
    }
    validate_wait_timeout(wait_timeout_ms)
}

async fn resolve_sftp_target(
    cli: &Cli,
    client: &IpcClient,
    host: Option<&str>,
    session: Option<&str>,
    context: &str,
) -> SkeinResult<(Option<String>, Option<String>)> {
    match (host, session) {
        (Some(host), None) => {
            let mut resolver = HostResolver::new(client, Duration::from_millis(cli.timeout_ms));
            Ok((Some(resolver.resolve(host).await?), None))
        }
        (None, Some(session)) => Ok((None, Some(session.to_owned()))),
        _ => Err(SkeinError::validation(format!(
            "{context} requires exactly one of --host or --session"
        ))),
    }
}

fn insert_sftp_target(
    params: &mut Map<String, Value>,
    host_id: Option<&str>,
    session_id: Option<&str>,
) {
    if let Some(host_id) = host_id {
        params.insert("host_id".to_owned(), json!(host_id));
    } else if let Some(session_id) = session_id {
        params.insert("session_id".to_owned(), json!(session_id));
    }
}

async fn call_sftp_mkdir(
    cli: &Cli,
    client: &IpcClient,
    host_id: Option<&str>,
    session_id: Option<&str>,
    path: &str,
) -> SkeinResult<()> {
    let mut params = Map::new();
    insert_sftp_target(&mut params, host_id, session_id);
    params.insert("path".to_owned(), json!(path));
    let request = request_with_flags(cli, methods::SFTP_MKDIR, Value::Object(params));
    let response = client
        .call_raw(request, Duration::from_millis(cli.timeout_ms))
        .await?;
    if response.ok {
        Ok(())
    } else {
        Err(response
            .error
            .unwrap_or_else(|| SkeinError::internal("sftp.mkdir failed")))
    }
}

async fn start_and_wait_operation(
    cli: &Cli,
    client: &IpcClient,
    method: &str,
    params: Value,
    wait_timeout_ms: u64,
) -> SkeinResult<Operation> {
    let started = client
        .call_raw(
            request_with_flags(cli, method, params),
            Duration::from_millis(cli.timeout_ms),
        )
        .await?;
    if !started.ok {
        return Err(started
            .error
            .unwrap_or_else(|| SkeinError::internal(format!("{method} failed"))));
    }
    let operation_id = started
        .operation_id
        .as_ref()
        .map(ToString::to_string)
        .or_else(|| {
            started
                .result
                .as_ref()
                .and_then(|value| value.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .ok_or_else(|| SkeinError::internal("daemon did not return an operation_id"))?;
    let wait = client
        .call_raw(
            Request::new(
                methods::OPERATION_WAIT,
                json!({ "id": operation_id, "timeout_ms": wait_timeout_ms }),
            ),
            wait_ipc_timeout(cli, wait_timeout_ms),
        )
        .await?;
    if !wait.ok {
        return Err(wait
            .error
            .unwrap_or_else(|| SkeinError::internal("operation.wait failed")));
    }
    let operation: Operation = serde_json::from_value(
        wait.result
            .ok_or_else(|| SkeinError::internal("operation.wait returned no result"))?,
    )
    .map_err(|error| SkeinError::internal(format!("invalid operation result: {error}")))?;
    if operation.status != OperationStatus::Succeeded {
        if let Some(error) = operation.error.clone() {
            return Err(error);
        }
        return Err(match operation.status {
            OperationStatus::Cancelled => SkeinError::new(
                ErrorCode::Cancelled,
                format!("operation {operation_id} cancelled"),
            ),
            OperationStatus::Interrupted => {
                SkeinError::unavailable(format!("operation {operation_id} interrupted"))
            }
            _ => SkeinError::internal(format!(
                "operation {operation_id} ended with status {}",
                operation.status.as_str()
            )),
        });
    }
    Ok(operation)
}

fn relative_remote_path(path: &Path) -> String {
    path.components()
        .filter(|component| component.as_os_str() != ".")
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn join_remote_path(root: &str, relative: &str) -> String {
    if relative.is_empty() {
        return root.to_owned();
    }
    let base = root.trim_end_matches('/');
    if base.is_empty() {
        format!("/{relative}")
    } else {
        format!("{base}/{relative}")
    }
}

struct LocalTree {
    directories: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

fn collect_local_tree(root: &Path) -> SkeinResult<LocalTree> {
    let metadata = std::fs::symlink_metadata(root).map_err(|error| {
        SkeinError::validation(format!(
            "cannot read local directory {}: {error}",
            root.display()
        ))
    })?;
    if !metadata.file_type().is_dir() {
        return Err(SkeinError::validation(format!(
            "local source {} is not a directory (drop --recursive for single-file upload)",
            root.display()
        )));
    }
    let mut tree = LocalTree {
        directories: vec![PathBuf::new()],
        files: Vec::new(),
    };
    collect_local_tree_inner(root, Path::new(""), &mut tree)?;
    Ok(tree)
}

fn collect_local_tree_inner(root: &Path, relative: &Path, tree: &mut LocalTree) -> SkeinResult<()> {
    let directory = root.join(relative);
    let mut entries = std::fs::read_dir(&directory)
        .map_err(|error| {
            SkeinError::validation(format!(
                "cannot read local directory {}: {error}",
                directory.display()
            ))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            SkeinError::validation(format!(
                "cannot read local directory {}: {error}",
                directory.display()
            ))
        })?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let child_relative = relative.join(entry.file_name());
        let file_type = entry.file_type().map_err(|error| {
            SkeinError::validation(format!(
                "cannot inspect local path {}: {error}",
                entry.path().display()
            ))
        })?;
        if file_type.is_dir() {
            tree.directories.push(child_relative.clone());
            collect_local_tree_inner(root, &child_relative, tree)?;
        } else if file_type.is_file() {
            tree.files.push(child_relative);
        } else {
            return Err(SkeinError::validation(format!(
                "recursive put does not follow symlinks or special files: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

fn build_recursive_put_params(
    args: &SftpPutArgs,
    host_id: Option<&str>,
    session_id: Option<&str>,
    local_path: &str,
    remote_path: &str,
) -> Value {
    let mut params = Map::new();
    insert_sftp_target(&mut params, host_id, session_id);
    params.insert("local_path".to_owned(), json!(local_path));
    params.insert("remote_path".to_owned(), json!(remote_path));
    insert_sftp_common(
        &mut params,
        args.max_bytes,
        args.chunk_size_bytes,
        args.verify,
        args.resume,
        args.no_overwrite,
        args.rate_limit_bps,
    );
    Value::Object(params)
}

fn build_recursive_get_params(
    args: &SftpGetArgs,
    host_id: Option<&str>,
    session_id: Option<&str>,
    remote_path: &str,
    local_path: &str,
) -> Value {
    let mut params = Map::new();
    insert_sftp_target(&mut params, host_id, session_id);
    params.insert("remote_path".to_owned(), json!(remote_path));
    params.insert("local_path".to_owned(), json!(local_path));
    insert_sftp_common(
        &mut params,
        args.max_bytes,
        args.chunk_size_bytes,
        args.verify,
        args.resume,
        args.no_overwrite,
        args.rate_limit_bps,
    );
    Value::Object(params)
}

fn render_recursive_sftp_summary(
    cli: &Cli,
    direction: &str,
    local_root: &str,
    remote_root: &str,
    directories: usize,
    operations: &[Operation],
) -> i32 {
    let started_at = std::time::Instant::now();
    let mut transferred_bytes = 0_u64;
    let mut transfers = Vec::new();
    for operation in operations {
        let Some(result) = &operation.result else {
            continue;
        };
        let Ok(transfer) = serde_json::from_value::<SftpTransferResult>(result.clone()) else {
            continue;
        };
        transferred_bytes = transferred_bytes.saturating_add(transfer.transferred_bytes);
        transfers.push(transfer);
    }
    if cli.json {
        let results: Vec<Value> = operations
            .iter()
            .map(|operation| {
                json!({
                    "operation_id": operation.id,
                    "operation": operation,
                })
            })
            .collect();
        let response = Response::success(
            RequestId::new(),
            json!({
                "ok": true,
                "direction": direction,
                "local_root": local_root,
                "remote_root": remote_root,
                "files": operations.len(),
                "directories": directories,
                "transferred_bytes": transferred_bytes,
                "results": results,
            }),
            None,
            ResponseMeta {
                server_version: VERSION.to_owned(),
                protocol_version: IPC_PROTOCOL_MAX,
                duration_ms: started_at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                dry_run: false,
                idempotent_replay: false,
            },
        );
        print_json(&response);
        return 0;
    }
    println!("Recursive {direction}: {local_root} -> {remote_root}");
    for transfer in &transfers {
        println!(
            "  {direction} {} -> {} ({} bytes)",
            transfer.local_path, transfer.remote_path, transfer.file_bytes
        );
    }
    println!(
        "Summary: {} files, {} directories, {} bytes",
        operations.len(),
        directories,
        transferred_bytes
    );
    0
}

async fn run_recursive_sftp_put(cli: &Cli, client: &IpcClient, args: &SftpPutArgs) -> i32 {
    if let Err(error) = validate_recursive_sftp(cli, args.no_wait, args.wait_timeout_ms) {
        return emit_local_error(cli, error);
    }
    let (host_id, session_id) = match resolve_sftp_target(
        cli,
        client,
        args.host.as_deref(),
        args.session.as_deref(),
        "sftp put",
    )
    .await
    {
        Ok(target) => target,
        Err(error) => return emit_local_error(cli, error),
    };
    let tree = match collect_local_tree(Path::new(&args.local_path)) {
        Ok(tree) => tree,
        Err(error) => return emit_local_error(cli, error),
    };
    for relative in &tree.directories {
        let remote_path = join_remote_path(&args.remote_path, &relative_remote_path(relative));
        if let Err(error) = call_sftp_mkdir(
            cli,
            client,
            host_id.as_deref(),
            session_id.as_deref(),
            &remote_path,
        )
        .await
        {
            return emit_local_error(cli, error);
        }
    }
    let mut operations = Vec::with_capacity(tree.files.len());
    for relative in &tree.files {
        let local_path = Path::new(&args.local_path).join(relative);
        let remote_path = join_remote_path(&args.remote_path, &relative_remote_path(relative));
        let params = build_recursive_put_params(
            args,
            host_id.as_deref(),
            session_id.as_deref(),
            &local_path.to_string_lossy(),
            &remote_path,
        );
        match start_and_wait_operation(cli, client, methods::SFTP_PUT, params, args.wait_timeout_ms)
            .await
        {
            Ok(operation) => operations.push(operation),
            Err(error) => return emit_local_error(cli, error),
        }
    }
    render_recursive_sftp_summary(
        cli,
        "put",
        &args.local_path,
        &args.remote_path,
        tree.directories.len(),
        &operations,
    )
}

async fn call_sftp_list_recursive(
    cli: &Cli,
    client: &IpcClient,
    host_id: Option<&str>,
    session_id: Option<&str>,
    path: &str,
) -> SkeinResult<SftpListResult> {
    let mut params = Map::new();
    insert_sftp_target(&mut params, host_id, session_id);
    params.insert("path".to_owned(), json!(path));
    params.insert("max_entries".to_owned(), json!(MAX_SFTP_LIST_LIMIT));
    let response = client
        .call_raw(
            request_with_flags(cli, methods::SFTP_LIST, Value::Object(params)),
            Duration::from_millis(cli.timeout_ms),
        )
        .await?;
    if !response.ok {
        return Err(response
            .error
            .unwrap_or_else(|| SkeinError::internal("sftp.list failed")));
    }
    serde_json::from_value(
        response
            .result
            .ok_or_else(|| SkeinError::internal("sftp.list returned no result"))?,
    )
    .map_err(|error| SkeinError::internal(format!("invalid sftp.list result: {error}")))
}

fn is_safe_recursive_entry_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0', ':']) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

fn recursive_local_child(local_root: &Path, local_dir: &Path, name: &str) -> SkeinResult<PathBuf> {
    if !is_safe_recursive_entry_name(name) {
        return Err(SkeinError::validation(format!(
            "recursive get rejected unsafe remote entry name {name:?}"
        )));
    }
    if !local_dir.starts_with(local_root) {
        return Err(SkeinError::validation(format!(
            "recursive get local directory {} is outside destination root {}",
            local_dir.display(),
            local_root.display()
        )));
    }
    let child = local_dir.join(name);
    if !child.starts_with(local_root) {
        return Err(SkeinError::validation(format!(
            "recursive get rejected local path {} outside destination root {}",
            child.display(),
            local_root.display()
        )));
    }
    Ok(child)
}

async fn run_recursive_sftp_get(cli: &Cli, client: &IpcClient, args: &SftpGetArgs) -> i32 {
    if let Err(error) = validate_recursive_sftp(cli, args.no_wait, args.wait_timeout_ms) {
        return emit_local_error(cli, error);
    }
    let (host_id, session_id) = match resolve_sftp_target(
        cli,
        client,
        args.host.as_deref(),
        args.session.as_deref(),
        "sftp get",
    )
    .await
    {
        Ok(target) => target,
        Err(error) => return emit_local_error(cli, error),
    };
    let local_root = PathBuf::from(&args.local_path);
    if local_root.exists() && !local_root.is_dir() {
        return emit_local_error(
            cli,
            SkeinError::validation(format!(
                "local destination {} is not a directory",
                local_root.display()
            )),
        );
    }
    if let Err(error) = std::fs::create_dir_all(&local_root) {
        return emit_local_error(
            cli,
            SkeinError::validation(format!(
                "cannot create local destination {}: {error}",
                local_root.display()
            )),
        );
    }
    let mut pending = VecDeque::new();
    pending.push_back((args.remote_path.clone(), local_root.clone()));
    let mut directories = 0_usize;
    let mut operations = Vec::new();
    while let Some((remote_dir, local_dir)) = pending.pop_front() {
        directories += 1;
        let listing = match call_sftp_list_recursive(
            cli,
            client,
            host_id.as_deref(),
            session_id.as_deref(),
            &remote_dir,
        )
        .await
        {
            Ok(listing) => listing,
            Err(error) => return emit_local_error(cli, error),
        };
        if listing.truncated {
            return emit_local_error(
                cli,
                SkeinError::validation(format!(
                    "remote directory {} has more than {MAX_SFTP_LIST_LIMIT} entries and cannot be listed completely",
                    listing.path
                )),
            );
        }
        for entry in listing.entries {
            let child = match recursive_local_child(&local_root, &local_dir, &entry.name) {
                Ok(child) => child,
                Err(error) => return emit_local_error(cli, error),
            };
            match entry.kind {
                SftpEntryType::Directory => {
                    if let Err(error) = std::fs::create_dir_all(&child) {
                        return emit_local_error(
                            cli,
                            SkeinError::validation(format!(
                                "cannot create local directory {}: {error}",
                                child.display()
                            )),
                        );
                    }
                    pending.push_back((entry.path, child));
                }
                SftpEntryType::File => {
                    if let Some(parent) = child.parent()
                        && let Err(error) = std::fs::create_dir_all(parent)
                    {
                        return emit_local_error(
                            cli,
                            SkeinError::validation(format!(
                                "cannot create local directory {}: {error}",
                                parent.display()
                            )),
                        );
                    }
                    let params = build_recursive_get_params(
                        args,
                        host_id.as_deref(),
                        session_id.as_deref(),
                        &entry.path,
                        &child.to_string_lossy(),
                    );
                    match start_and_wait_operation(
                        cli,
                        client,
                        methods::SFTP_GET,
                        params,
                        args.wait_timeout_ms,
                    )
                    .await
                    {
                        Ok(operation) => operations.push(operation),
                        Err(error) => return emit_local_error(cli, error),
                    }
                }
                SftpEntryType::Symlink | SftpEntryType::Other => {
                    return emit_local_error(
                        cli,
                        SkeinError::validation(format!(
                            "recursive get does not follow remote symlink or special entry: {}",
                            entry.path
                        )),
                    );
                }
            }
        }
    }
    render_recursive_sftp_summary(
        cli,
        "get",
        &args.local_path,
        &args.remote_path,
        directories,
        &operations,
    )
}

fn wait_ipc_timeout(cli: &Cli, wait_timeout_ms: u64) -> Duration {
    Duration::from_millis(
        cli.timeout_ms
            .max(wait_timeout_ms.saturating_add(5_000))
            .min(MAX_LOCAL_TIMEOUT_MS),
    )
}

async fn prepare(cli: &Cli, client: &IpcClient) -> SkeinResult<Prepared> {
    let mut prepared = prepare_unresolved(cli, client).await?;
    resolve_prepared_host_refs(client, Duration::from_millis(cli.timeout_ms), &mut prepared)
        .await?;
    Ok(prepared)
}

async fn resolve_prepared_host_refs(
    client: &IpcClient,
    timeout: Duration,
    prepared: &mut Prepared,
) -> SkeinResult<()> {
    let request = match prepared {
        Prepared::Single { request, .. }
        | Prepared::OperationStart { request, .. }
        | Prepared::OperationWait { request, .. }
        | Prepared::HostExport { request, .. }
        | Prepared::CredentialExport { request, .. }
        | Prepared::SessionRead { request, .. } => request,
    };
    let mut resolver = HostResolver::new(client, timeout);
    let host_ref = request
        .params
        .get("host_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(reference) = host_ref {
        let resolved = resolver.resolve(&reference).await?;
        if let Some(object) = request.params.as_object_mut() {
            object.insert("host_id".to_owned(), json!(resolved));
        }
    }
    let host_refs = request
        .params
        .get("host_ids")
        .and_then(Value::as_array)
        .and_then(|references| {
            references
                .iter()
                .map(Value::as_str)
                .map(|value| value.map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        });
    if let Some(references) = host_refs {
        let mut resolved = Vec::with_capacity(references.len());
        for reference in &references {
            resolved.push(resolver.resolve(reference).await?);
        }
        if let Some(object) = request.params.as_object_mut() {
            object.insert("host_ids".to_owned(), json!(resolved));
        }
    }
    Ok(())
}

async fn prepare_unresolved(cli: &Cli, client: &IpcClient) -> SkeinResult<Prepared> {
    let timeout = Duration::from_millis(cli.timeout_ms);
    match &cli.command {
        Command::Health => Ok(single(
            request_with_flags(cli, methods::SYSTEM_HEALTH, json!({})),
            OutputShape::Health,
        )),
        Command::Status => Err(SkeinError::internal("status is handled separately")),
        Command::Version => Ok(single(
            request_with_flags(cli, methods::SYSTEM_VERSION, json!({})),
            OutputShape::Version,
        )),
        Command::Host(args) => match &args.command {
            HostCommand::List(args) => {
                let params = json!({
                    "search": &args.search,
                    "group_id": &args.group,
                    "tags": &args.tags,
                    "limit": args.limit,
                    "offset": args.offset,
                    "sort": args.sort.as_str(),
                    "descending": args.desc,
                });
                Ok(single(
                    request_with_flags(cli, methods::HOST_LIST, params),
                    OutputShape::HostPage,
                ))
            }
            HostCommand::Get { id } => Ok(single(
                request_with_flags(cli, methods::HOST_GET, json!({ "id": id })),
                OutputShape::Host,
            )),
            HostCommand::Create(args) => {
                let params = build_host_create(args)?;
                Ok(single(
                    request_with_flags(cli, methods::HOST_CREATE, params),
                    OutputShape::Host,
                ))
            }
            HostCommand::Update(args) => {
                let params = build_host_update(client, timeout, args).await?;
                Ok(single(
                    request_with_flags(cli, methods::HOST_UPDATE, params),
                    OutputShape::Host,
                ))
            }
            HostCommand::Delete { id, revision } => {
                let mut params = Map::new();
                params.insert("id".to_owned(), json!(id));
                if let Some(revision) = revision {
                    params.insert("expected_revision".to_owned(), json!(revision));
                }
                Ok(single(
                    request_with_flags(cli, methods::HOST_DELETE, Value::Object(params)),
                    OutputShape::Delete,
                ))
            }
            HostCommand::Test(args) => {
                validate_wait_timeout(args.wait_timeout_ms)?;
                Ok(Prepared::OperationStart {
                    request: request_with_flags(
                        cli,
                        methods::HOST_TEST_CONNECTION,
                        json!({ "id": &args.id }),
                    ),
                    wait: args.wait,
                    wait_timeout_ms: args.wait_timeout_ms,
                    immediate_shape: OutputShape::Operation,
                    exec_exit: false,
                    quiet: false,
                })
            }
            HostCommand::Export(args) => {
                let request =
                    request_with_flags(cli, methods::HOST_EXPORT, build_host_export_params(args));
                Ok(Prepared::HostExport {
                    request,
                    output: args.output.clone(),
                })
            }
            HostCommand::Import(args) => {
                let document: HostExportDocument =
                    serde_json::from_value(read_json_input(&args.file)?).map_err(|error| {
                        SkeinError::invalid_request(format!(
                            "invalid host import document: {error}"
                        ))
                    })?;
                Ok(single(
                    request_with_flags(
                        cli,
                        methods::HOST_IMPORT,
                        json!({
                            "document": document,
                            "conflict_policy": args.conflict_policy.as_str(),
                            "allow_missing_credentials": args.allow_missing_credentials,
                        }),
                    ),
                    OutputShape::Pretty,
                ))
            }
        },
        Command::Group(args) => match &args.command {
            GroupCommand::List => Ok(single(
                request_with_flags(cli, methods::GROUP_LIST, json!({})),
                OutputShape::GroupList,
            )),
            GroupCommand::Get { id } => Ok(single(
                request_with_flags(cli, methods::GROUP_GET, json!({ "id": id })),
                OutputShape::Group,
            )),
            GroupCommand::Create {
                name,
                description,
                order,
            } => {
                let mut params = Map::new();
                params.insert("name".to_owned(), json!(name));
                if let Some(description) = description {
                    params.insert("description".to_owned(), json!(description));
                }
                if let Some(order) = order {
                    params.insert("sort_order".to_owned(), json!(order));
                }
                Ok(single(
                    request_with_flags(cli, methods::GROUP_CREATE, Value::Object(params)),
                    OutputShape::Group,
                ))
            }
            GroupCommand::Update {
                id,
                name,
                description,
                clear_description,
                order,
                revision,
            } => {
                let mut patch = Map::new();
                if let Some(name) = name {
                    patch.insert("name".to_owned(), json!(name));
                }
                if *clear_description {
                    patch.insert("description".to_owned(), Value::Null);
                } else if let Some(description) = description {
                    patch.insert("description".to_owned(), json!(description));
                }
                if let Some(order) = order {
                    patch.insert("sort_order".to_owned(), json!(order));
                }
                if patch.is_empty() {
                    return Err(SkeinError::validation(
                        "group update requires at least one patch field",
                    ));
                }
                let expected_revision = match revision {
                    Some(revision) => *revision,
                    None => fetch_group(client, timeout, id).await?.revision,
                };
                Ok(single(
                    request_with_flags(
                        cli,
                        methods::GROUP_UPDATE,
                        json!({
                            "id": id,
                            "expected_revision": expected_revision,
                            "patch": Value::Object(patch),
                        }),
                    ),
                    OutputShape::Group,
                ))
            }
            GroupCommand::Delete { id, revision } => {
                let mut params = Map::new();
                params.insert("id".to_owned(), json!(id));
                if let Some(revision) = revision {
                    params.insert("expected_revision".to_owned(), json!(revision));
                }
                Ok(single(
                    request_with_flags(cli, methods::GROUP_DELETE, Value::Object(params)),
                    OutputShape::Delete,
                ))
            }
        },
        Command::Operation(args) => match &args.command {
            OperationCommand::Get { id } => Ok(single(
                request_with_flags(cli, methods::OPERATION_GET, json!({ "id": id })),
                OutputShape::Operation,
            )),
            OperationCommand::List {
                status,
                limit,
                offset,
            } => Ok(single(
                request_with_flags(
                    cli,
                    methods::OPERATION_LIST,
                    json!({
                        "status": status.map(|value| value.as_str()),
                        "limit": limit,
                        "offset": offset,
                    }),
                ),
                OutputShape::OperationList,
            )),
            OperationCommand::Wait {
                id,
                wait_timeout_ms,
            } => {
                validate_wait_timeout(*wait_timeout_ms)?;
                Ok(Prepared::OperationWait {
                    request: Request::new(
                        methods::OPERATION_WAIT,
                        json!({ "id": id, "timeout_ms": wait_timeout_ms }),
                    ),
                    wait_timeout_ms: *wait_timeout_ms,
                })
            }
            OperationCommand::Cancel { id } => Ok(single(
                request_with_flags(cli, methods::OPERATION_CANCEL, json!({ "id": id })),
                OutputShape::Operation,
            )),
            OperationCommand::Logs { .. } => {
                Err(SkeinError::internal("operation logs is handled separately"))
            }
        },
        Command::Events(_) | Command::Batch(_) => Err(SkeinError::internal(
            "streaming and batch commands are handled separately",
        )),
        Command::Credential(args) => match &args.command {
            CredentialCommand::Status => Ok(single(
                request_with_flags(cli, methods::CREDENTIAL_STATUS, json!({})),
                OutputShape::CredentialStatus,
            )),
            CredentialCommand::List => Ok(single(
                request_with_flags(cli, methods::CREDENTIAL_LIST, json!({})),
                OutputShape::CredentialList,
            )),
            CredentialCommand::Get { id } => Ok(single(
                request_with_flags(cli, methods::CREDENTIAL_GET, json!({ "id": id })),
                OutputShape::Credential,
            )),
            CredentialCommand::Import { kind, label, raw } => {
                let mut secret = read_stdin_utf8()?;
                if !raw && secret.ends_with('\n') {
                    secret.pop();
                    if secret.ends_with('\r') {
                        secret.pop();
                    }
                }
                if secret.is_empty() {
                    return Err(SkeinError::validation(
                        "credential import requires a non-empty secret on stdin",
                    ));
                }
                Ok(single(
                    request_with_flags(
                        cli,
                        methods::CREDENTIAL_IMPORT,
                        json!({
                            "kind": kind.as_str(),
                            "label": label,
                            "secret": secret,
                        }),
                    ),
                    OutputShape::Credential,
                ))
            }
            CredentialCommand::Update { id, label } => Ok(single(
                request_with_flags(
                    cli,
                    methods::CREDENTIAL_UPDATE,
                    json!({ "id": id, "label": label }),
                ),
                OutputShape::Credential,
            )),
            CredentialCommand::Delete { id } => Ok(single(
                request_with_flags(cli, methods::CREDENTIAL_DELETE, json!({ "id": id })),
                OutputShape::Delete,
            )),
            CredentialCommand::Rotate { id, kek } => Ok(single(
                request_with_flags(
                    cli,
                    methods::CREDENTIAL_ROTATE,
                    json!({
                        "id": id,
                        "rotate_kek": kek,
                    }),
                ),
                OutputShape::Pretty,
            )),
            CredentialCommand::Export {
                ids,
                output,
                passphrase_file,
            } => {
                let passphrase = read_passphrase(passphrase_file.as_deref())?;
                let request = request_with_flags(
                    cli,
                    methods::CREDENTIAL_EXPORT,
                    json!({
                        "ids": ids,
                        "passphrase": passphrase,
                    }),
                );
                Ok(Prepared::CredentialExport {
                    request,
                    output: output.clone(),
                })
            }
            CredentialCommand::ImportBundle {
                file,
                passphrase_file,
                no_preserve_refs,
            } => {
                if file == "-" && passphrase_file.is_none() {
                    return Err(SkeinError::validation(
                        "import-bundle with `-` requires --passphrase-file so bundle and passphrase do not share stdin",
                    ));
                }
                let bundle = read_json_input(file)?;
                let passphrase = read_passphrase(passphrase_file.as_deref())?;
                Ok(single(
                    request_with_flags(
                        cli,
                        methods::CREDENTIAL_IMPORT_BUNDLE,
                        json!({
                            "bundle": bundle,
                            "passphrase": passphrase,
                            "preserve_refs": !no_preserve_refs,
                        }),
                    ),
                    OutputShape::Pretty,
                ))
            }
        },
        Command::Session(args) => match &args.command {
            SessionCommand::Open(args) => Ok(single(
                request_with_flags(cli, methods::SESSION_OPEN, build_session_open(args)),
                OutputShape::Session,
            )),
            SessionCommand::List => Ok(single(
                request_with_flags(cli, methods::SESSION_LIST, json!({})),
                OutputShape::SessionList,
            )),
            SessionCommand::Get { id } => Ok(single(
                request_with_flags(cli, methods::SESSION_GET, json!({ "id": id })),
                OutputShape::Session,
            )),
            SessionCommand::Read(args) => Ok(Prepared::SessionRead {
                request: request_with_flags(cli, methods::SESSION_READ, build_session_read(args)),
                strip_ansi: args.strip_ansi,
            }),
            SessionCommand::Send(args) => Ok(single(
                request_with_flags(cli, methods::SESSION_SEND, build_session_send(args)?),
                OutputShape::SessionSend,
            )),
            SessionCommand::Resize(args) => Ok(single(
                request_with_flags(cli, methods::SESSION_RESIZE, build_session_resize(args)),
                OutputShape::Session,
            )),
            SessionCommand::Close { id } => Ok(single(
                request_with_flags(cli, methods::SESSION_CLOSE, json!({ "id": id })),
                OutputShape::Session,
            )),
        },
        Command::Exec(args) => {
            validate_wait_timeout(args.wait_timeout_ms)?;
            if args.quiet && cli.json {
                return Err(SkeinError::validation(
                    "--quiet/--raw cannot be combined with --json; use default metadata output or JSON",
                ));
            }
            if args.quiet && args.detach {
                return Err(SkeinError::validation(
                    "--quiet/--raw requires waiting for completion and cannot be combined with --detach/--no-wait",
                ));
            }
            if args.quiet && cli.dry_run {
                return Err(SkeinError::validation(
                    "--quiet/--raw has no remote output with --dry-run",
                ));
            }
            let params = build_exec_params(args)?;
            Ok(Prepared::OperationStart {
                request: request_with_flags(cli, methods::EXEC_START, params),
                wait: !args.detach,
                wait_timeout_ms: args.wait_timeout_ms,
                immediate_shape: if cli.dry_run {
                    OutputShape::ExecPreview
                } else {
                    OutputShape::Operation
                },
                exec_exit: true,
                quiet: args.quiet,
            })
        }
        Command::Sftp(args) => match &args.command {
            SftpCommand::Ls(args) => Ok(single_with_timeout(
                request_with_flags(cli, methods::SFTP_LIST, build_sftp_list_params(args)?),
                OutputShape::SftpList,
                args.list_timeout_ms
                    .map(|timeout| timeout.saturating_add(5_000)),
            )),
            SftpCommand::Put(args) => {
                validate_wait_timeout(args.wait_timeout_ms)?;
                Ok(Prepared::OperationStart {
                    request: request_with_flags(
                        cli,
                        methods::SFTP_PUT,
                        build_sftp_put_params(args)?,
                    ),
                    wait: !args.no_wait,
                    wait_timeout_ms: args.wait_timeout_ms,
                    immediate_shape: if cli.dry_run {
                        OutputShape::Pretty
                    } else {
                        OutputShape::Operation
                    },
                    exec_exit: false,
                    quiet: false,
                })
            }
            SftpCommand::Get(args) => {
                validate_wait_timeout(args.wait_timeout_ms)?;
                Ok(Prepared::OperationStart {
                    request: request_with_flags(
                        cli,
                        methods::SFTP_GET,
                        build_sftp_get_params(args)?,
                    ),
                    wait: !args.no_wait,
                    wait_timeout_ms: args.wait_timeout_ms,
                    immediate_shape: if cli.dry_run {
                        OutputShape::Pretty
                    } else {
                        OutputShape::Operation
                    },
                    exec_exit: false,
                    quiet: false,
                })
            }
        },
        Command::Settings(args) => match &args.command {
            SettingsCommand::List => Ok(single(
                request_with_flags(cli, methods::SETTINGS_LIST, json!({})),
                OutputShape::SettingsList,
            )),
            SettingsCommand::Get { key } => Ok(single(
                request_with_flags(cli, methods::SETTINGS_GET, json!({ "key": key })),
                OutputShape::Setting,
            )),
            SettingsCommand::Set { key, value, file } => {
                let parsed = match (value, file) {
                    (Some(raw), None) => serde_json::from_str::<Value>(raw).map_err(|error| {
                        SkeinError::invalid_request(format!(
                            "setting value must be valid JSON: {error}"
                        ))
                    })?,
                    (None, Some(file)) => read_json_input(file)?,
                    _ => {
                        return Err(SkeinError::validation(
                            "settings set requires VALUE_JSON or --file",
                        ));
                    }
                };
                Ok(single(
                    request_with_flags(
                        cli,
                        methods::SETTINGS_SET,
                        json!({ "key": key, "value": parsed }),
                    ),
                    OutputShape::Setting,
                ))
            }
        },
        Command::Audit(args) => match &args.command {
            AuditCommand::List {
                filter,
                limit,
                offset,
            } => Ok(single(
                request_with_flags(
                    cli,
                    methods::AUDIT_LIST,
                    build_audit_params(filter, *limit, *offset)?,
                ),
                OutputShape::AuditList,
            )),
            AuditCommand::Export { .. } => {
                Err(SkeinError::internal("audit export is handled separately"))
            }
        },
        Command::Diagnose => Ok(single(
            request_with_flags(cli, methods::SYSTEM_DIAGNOSE, json!({})),
            OutputShape::Diagnosis,
        )),
        Command::Network(args) => match &args.command {
            NetworkCommand::Status => Ok(single(
                request_with_flags(cli, methods::NETWORK_STATUS, json!({})),
                OutputShape::NetworkStatus,
            )),
            NetworkCommand::Test(test) => Ok(single(
                request_with_flags(
                    cli,
                    methods::NETWORK_TEST,
                    json!({
                        "coordination_url": test.coordination_url,
                        "relay_url": test.relay_url,
                        "failover_coordination_urls": test.failover_coordination_urls,
                        "failover_relay_urls": test.failover_relay_urls,
                        "ca_file": test.ca_file,
                        "network_id": test.network_id,
                        "timeout_ms": test.timeout_ms,
                    }),
                ),
                OutputShape::Pretty,
            )),
            NetworkCommand::Disconnect => Ok(single(
                request_with_flags(cli, methods::NETWORK_DISCONNECT, json!({})),
                OutputShape::Pretty,
            )),
            NetworkCommand::Nodes(nodes) => Ok(single(
                request_with_flags(
                    cli,
                    methods::NETWORK_SERVER_NODES,
                    admin_endpoint_params(&nodes.admin),
                ),
                OutputShape::Pretty,
            )),
            NetworkCommand::Group(group) => match &group.command {
                NetworkGroupCommand::Create(create) => {
                    let mut params = admin_endpoint_params(&create.admin);
                    if let Some(object) = params.as_object_mut() {
                        object.insert("name".to_owned(), json!(create.name));
                        object.insert("node_ids".to_owned(), json!(create.node_ids));
                        object.insert("all_nodes".to_owned(), json!(create.all_nodes));
                    }
                    Ok(single(
                        request_with_flags(cli, methods::NETWORK_GROUP_CREATE, params),
                        OutputShape::Pretty,
                    ))
                }
                NetworkGroupCommand::List(list) => Ok(single(
                    request_with_flags(
                        cli,
                        methods::NETWORK_GROUP_LIST,
                        admin_endpoint_params(&list.admin),
                    ),
                    OutputShape::Pretty,
                )),
                NetworkGroupCommand::Update(update) => {
                    let mut params = admin_endpoint_params(&update.admin);
                    if let Some(object) = params.as_object_mut() {
                        object.insert("group_id".to_owned(), json!(update.group_id));
                        if let Some(name) = &update.name {
                            object.insert("name".to_owned(), json!(name));
                        }
                        if update.clear_nodes {
                            object.insert("node_ids".to_owned(), json!(Vec::<String>::new()));
                        } else if !update.node_ids.is_empty() {
                            object.insert("node_ids".to_owned(), json!(update.node_ids));
                        }
                        if update.all_nodes {
                            object.insert("all_nodes".to_owned(), json!(true));
                        } else if update.explicit_nodes {
                            object.insert("all_nodes".to_owned(), json!(false));
                        }
                        if let Some(revision) = update.revision {
                            object.insert("expected_revision".to_owned(), json!(revision));
                        }
                    }
                    Ok(single(
                        request_with_flags(cli, methods::NETWORK_GROUP_UPDATE, params),
                        OutputShape::Pretty,
                    ))
                }
                NetworkGroupCommand::Delete(delete) => {
                    let mut params = admin_endpoint_params(&delete.admin);
                    if let Some(object) = params.as_object_mut() {
                        object.insert("group_id".to_owned(), json!(delete.group_id));
                        if let Some(revision) = delete.revision {
                            object.insert("expected_revision".to_owned(), json!(revision));
                        }
                    }
                    Ok(single(
                        request_with_flags(cli, methods::NETWORK_GROUP_DELETE, params),
                        OutputShape::Pretty,
                    ))
                }
            },
            NetworkCommand::Connect(connect) => {
                validate_wait_timeout(connect.wait_timeout_ms)?;
                let token = resolve_optional_token(&connect.enrollment)?;
                let service_proxies = parse_service_proxies(&connect.service_proxies)?;
                let params = json!({
                    "network_id": connect.network_id,
                    "node_name": connect.node_name,
                    "coordination_url": connect.coordination_url,
                    "relay_url": connect.relay_url,
                    "failover_coordination_urls": connect.failover_coordination_urls,
                    "failover_relay_urls": connect.failover_relay_urls,
                    "ca_file": connect.ca_file,
                    "enrollment_token": token,
                    "interface_name": connect.interface_name,
                    "listen_port": connect.listen_port,
                    "direct_mode": if connect.relay_only { "relay_only" } else { "auto" },
                    "enable_tun": !connect.no_tun,
                    "auto_connect": connect.auto_connect,
                    "service_proxies": service_proxies,
                    "selected_node_ids": connect.node_ids,
                    "network_group": connect.group,
                    "server_url": connect.server_url,
                    "admin_cert_file": connect.admin_cert_file,
                    "admin_key_file": connect.admin_key_file,
                    "admin_ca_file": connect.admin_ca_file,
                });
                Ok(Prepared::OperationStart {
                    request: request_with_flags(cli, methods::NETWORK_CONNECT, params),
                    wait: !connect.no_wait,
                    wait_timeout_ms: connect.wait_timeout_ms,
                    immediate_shape: OutputShape::Pretty,
                    exec_exit: false,
                    quiet: false,
                })
            }
            NetworkCommand::Token(args) => match &args.command {
                NetworkTokenCommand::Create(create) => Ok(single(
                    request_with_flags(
                        cli,
                        methods::NETWORK_TOKEN_CREATE,
                        json!({
                            "server_url": create.admin_url,
                            "admin_cert_file": create.admin_cert_file,
                            "admin_key_file": create.admin_key_file,
                            "admin_ca_file": create.admin_ca_file,
                            "network_id": create.network_id,
                            "tenant_id": create.tenant_id,
                            "node_name": create.node_name,
                            "ttl_seconds": create.ttl_seconds,
                        }),
                    ),
                    OutputShape::Pretty,
                )),
            },
            NetworkCommand::DirectMode(mode) => Ok(single(
                request_with_flags(
                    cli,
                    methods::NETWORK_SET_DIRECT_MODE,
                    json!({ "mode": mode.mode.as_str() }),
                ),
                OutputShape::Pretty,
            )),
        },
        Command::Service(args) => match &args.command {
            ServiceCommand::List => Ok(single(
                request_with_flags(cli, methods::SERVICE_LIST, json!({})),
                OutputShape::ServiceList,
            )),
            ServiceCommand::Get { id } => Ok(single(
                request_with_flags(cli, methods::SERVICE_GET, json!({ "id": id })),
                OutputShape::Service,
            )),
            ServiceCommand::Create(args) => Ok(single(
                request_with_flags(cli, methods::SERVICE_CREATE, build_service_create(args)?),
                OutputShape::Service,
            )),
            ServiceCommand::Update(args) => {
                let params = build_service_update(client, timeout, args).await?;
                Ok(single(
                    request_with_flags(cli, methods::SERVICE_UPDATE, params),
                    OutputShape::Service,
                ))
            }
            ServiceCommand::Delete { id, revision } => {
                let mut params = Map::new();
                params.insert("id".to_owned(), json!(id));
                if let Some(revision) = revision {
                    params.insert("expected_revision".to_owned(), json!(revision));
                }
                Ok(single(
                    request_with_flags(cli, methods::SERVICE_DELETE, Value::Object(params)),
                    OutputShape::Delete,
                ))
            }
        },
        Command::Forward(args) => match &args.command {
            ForwardCommand::List => Ok(single(
                request_with_flags(cli, methods::FORWARD_LIST, json!({})),
                OutputShape::ForwardList,
            )),
            ForwardCommand::Get { id } => Ok(single(
                request_with_flags(cli, methods::FORWARD_GET, json!({ "id": id })),
                OutputShape::Forward,
            )),
            ForwardCommand::Create(args) => Ok(single(
                request_with_flags(cli, methods::FORWARD_CREATE, build_forward_create(args)?),
                OutputShape::Forward,
            )),
            ForwardCommand::Update(args) => {
                let params = build_forward_update(client, timeout, args).await?;
                Ok(single(
                    request_with_flags(cli, methods::FORWARD_UPDATE, params),
                    OutputShape::Forward,
                ))
            }
            ForwardCommand::Delete { id, revision } => {
                let mut params = Map::new();
                params.insert("id".to_owned(), json!(id));
                if let Some(revision) = revision {
                    params.insert("expected_revision".to_owned(), json!(revision));
                }
                Ok(single(
                    request_with_flags(cli, methods::FORWARD_DELETE, Value::Object(params)),
                    OutputShape::Delete,
                ))
            }
            ForwardCommand::Start { id } => Ok(single(
                request_with_flags(cli, methods::FORWARD_START, json!({ "id": id })),
                OutputShape::Forward,
            )),
            ForwardCommand::Stop { id } => Ok(single(
                request_with_flags(cli, methods::FORWARD_STOP, json!({ "id": id })),
                OutputShape::Forward,
            )),
            ForwardCommand::Status { id } => {
                let params = match id {
                    Some(id) => json!({ "id": id }),
                    None => json!({}),
                };
                Ok(single(
                    request_with_flags(cli, methods::FORWARD_STATUS, params),
                    OutputShape::ForwardStatus,
                ))
            }
            ForwardCommand::History {
                id,
                since,
                until,
                limit,
            } => {
                let mut params = Map::new();
                if let Some(id) = id {
                    params.insert("forward_id".to_owned(), json!(id));
                }
                if let Some(since) = since {
                    params.insert("since".to_owned(), json!(since));
                }
                if let Some(until) = until {
                    params.insert("until".to_owned(), json!(until));
                }
                if let Some(limit) = limit {
                    params.insert("limit".to_owned(), json!(limit));
                }
                Ok(single(
                    request_with_flags(
                        cli,
                        methods::FORWARD_TRAFFIC_HISTORY,
                        Value::Object(params),
                    ),
                    OutputShape::ForwardHistory,
                ))
            }
        },
        Command::Node(args) => match &args.command {
            NodeCommand::List => Ok(single(
                request_with_flags(cli, methods::NETWORK_NODE_LIST, json!({})),
                OutputShape::Pretty,
            )),
            NodeCommand::Enroll(enroll) => {
                let token = resolve_required_token(&enroll.enrollment)?;
                Ok(single(
                    request_with_flags(
                        cli,
                        methods::NODE_ENROLL,
                        json!({
                            "network_id": enroll.network_id,
                            "node_name": enroll.node_name,
                            "coordination_url": enroll.coordination_url,
                            "failover_coordination_urls": enroll.failover_coordination_urls,
                            "ca_file": enroll.ca_file,
                            "enrollment_token": token,
                        }),
                    ),
                    OutputShape::Pretty,
                ))
            }
            NodeCommand::Deploy(deploy) => {
                validate_wait_timeout(deploy.wait_timeout_ms)?;
                let token = resolve_required_token(&deploy.enrollment)?;
                let ca_pem = read_text_input(&deploy.ca_file)?;
                let params = json!({
                    "host_id": deploy.host_id,
                    "network_id": deploy.network_id,
                    "node_name": deploy.node_name,
                    "coordination_url": deploy.coordination_url,
                    "relay_url": deploy.relay_url,
                    "failover_coordination_urls": deploy.failover_coordination_urls,
                    "failover_relay_urls": deploy.failover_relay_urls,
                    "ca_cert_pem": ca_pem,
                    "enrollment_token": token,
                    "agent_binary_path": deploy.agent_binary,
                    "service_proxies": parse_service_proxies(&deploy.service_proxies)?,
                    "service_mode": deploy.service_mode.as_str(),
                    "remote_bin_dir": deploy.remote_bin_dir,
                    "direct_mode": if deploy.relay_only { "relay_only" } else { "auto" },
                    "enable_tun": !deploy.no_tun,
                    "force_install": deploy.force_install,
                    "single_binary": deploy.single_binary,
                });
                Ok(Prepared::OperationStart {
                    request: request_with_flags(cli, methods::NODE_DEPLOY, params),
                    wait: !deploy.no_wait,
                    wait_timeout_ms: deploy.wait_timeout_ms,
                    immediate_shape: OutputShape::Pretty,
                    exec_exit: false,
                    quiet: false,
                })
            }
            NodeCommand::InstallCommand(install) => {
                let token = resolve_required_token(&install.enrollment)?;
                Ok(single(
                    request_with_flags(
                        cli,
                        methods::NODE_INSTALL_COMMAND,
                        json!({
                            "network_id": install.network_id,
                            "node_name": install.node_name,
                            "coordination_url": install.coordination_url,
                            "relay_url": install.relay_url,
                            "failover_coordination_urls": install.failover_coordination_urls,
                            "failover_relay_urls": install.failover_relay_urls,
                            "enrollment_token": token,
                            "platform": install.platform,
                            "agent_binary_path": install.agent_binary,
                            "ca_file": install.ca_file,
                            "service_proxies": parse_service_proxies(&install.service_proxies)?,
                        }),
                    ),
                    OutputShape::Pretty,
                ))
            }
            NodeCommand::AgentExport(export) => {
                let token = resolve_required_token(&export.enrollment)?;
                Ok(single(
                    request_with_flags(
                        cli,
                        methods::NODE_AGENT_EXPORT,
                        json!({
                            "network_id": export.network_id,
                            "node_name": export.node_name,
                            "coordination_url": export.coordination_url,
                            "relay_url": export.relay_url,
                            "failover_coordination_urls": export.failover_coordination_urls,
                            "failover_relay_urls": export.failover_relay_urls,
                            "enrollment_token": token,
                            "ca_file": export.ca_file,
                            "agent_binary_path": export.agent_binary,
                            "output_dir": export.output_dir,
                            "direct_mode": if export.relay_only { "relay_only" } else { "auto" },
                            "enable_tun": !export.no_tun,
                            "service_proxies": parse_service_proxies(&export.service_proxies)?,
                        }),
                    ),
                    OutputShape::Pretty,
                ))
            }
            NodeCommand::Revoke(revoke) => Ok(single(
                request_with_flags(
                    cli,
                    methods::NODE_REVOKE,
                    json!({
                        "server_url": revoke.admin_url,
                        "admin_cert_file": revoke.admin_cert_file,
                        "admin_key_file": revoke.admin_key_file,
                        "admin_ca_file": revoke.admin_ca_file,
                        "node_id": revoke.node_id,
                    }),
                ),
                OutputShape::Pretty,
            )),
        },
        Command::Vip(args) => match &args.command {
            VipCommand::List => Ok(single(
                request_with_flags(cli, methods::NETWORK_VIP_LIST, json!({})),
                OutputShape::Pretty,
            )),
        },
    }
}

fn resolve_optional_token(args: &EnrollmentTokenArgs) -> SkeinResult<Option<String>> {
    if let Some(token) = &args.token {
        let token = token.trim();
        if token.is_empty() {
            return Err(SkeinError::validation("--token must not be empty"));
        }
        return Ok(Some(token.to_owned()));
    }
    if let Some(path) = &args.token_file {
        let token = std::fs::read_to_string(path).map_err(|error| {
            SkeinError::validation(format!("cannot read token file {path}: {error}"))
        })?;
        let token = token.trim();
        if token.is_empty() {
            return Err(SkeinError::validation("token file is empty"));
        }
        return Ok(Some(token.to_owned()));
    }
    if args.token_stdin {
        let token = read_stdin_utf8()?;
        let token = token.trim();
        if token.is_empty() {
            return Err(SkeinError::validation("stdin enrollment token is empty"));
        }
        return Ok(Some(token.to_owned()));
    }
    if let Some(token) = enrollment_token_from_env() {
        return Ok(Some(token));
    }
    Ok(None)
}

fn enrollment_token_from_env() -> Option<String> {
    ["SKEIN_ENROLL_TOKEN", "VELA_ENROLL_TOKEN"]
        .into_iter()
        .find_map(|name| {
            std::env::var(name)
                .ok()
                .map(|token| token.trim().to_owned())
                .filter(|token| !token.is_empty())
        })
}

fn resolve_required_token(args: &EnrollmentTokenArgs) -> SkeinResult<String> {
    resolve_optional_token(args)?.ok_or_else(|| {
        SkeinError::validation(
            "enrollment token is required (--token, --token-file, --token-stdin, or SKEIN_ENROLL_TOKEN)",
        )
    })
}

fn single(request: Request, shape: OutputShape) -> Prepared {
    Prepared::Single {
        request,
        shape,
        timeout_ms: None,
    }
}

fn single_with_timeout(request: Request, shape: OutputShape, timeout_ms: Option<u64>) -> Prepared {
    Prepared::Single {
        request,
        shape,
        timeout_ms,
    }
}

fn request_with_flags(cli: &Cli, method: &str, params: Value) -> Request {
    let mut request = Request::new(method, params);
    request.dry_run = cli.dry_run;
    request.idempotency_key = cli.idempotency_key.clone();
    request
}

fn admin_endpoint_params(admin: &AdminEndpointArgs) -> Value {
    json!({
        "server_url": admin.server_url,
        "admin_cert_file": admin.admin_cert_file,
        "admin_key_file": admin.admin_key_file,
        "admin_ca_file": admin.admin_ca_file,
        "network_id": admin.network_id,
    })
}

fn validate_wait_timeout(value: u64) -> SkeinResult<()> {
    if value == 0 || value > 300_000 {
        return Err(SkeinError::validation(
            "--wait-timeout-ms must be between 1 and 300000",
        ));
    }
    Ok(())
}

async fn fetch_host(client: &IpcClient, timeout: Duration, id: &str) -> SkeinResult<Host> {
    let response = client
        .call(
            Request::new(methods::HOST_GET, json!({ "id": id })),
            timeout,
        )
        .await?;
    let result = response
        .result
        .ok_or_else(|| SkeinError::internal("host.get returned no result"))?;
    serde_json::from_value(result)
        .map_err(|error| SkeinError::internal(format!("invalid host.get result: {error}")))
}

async fn fetch_group(client: &IpcClient, timeout: Duration, id: &str) -> SkeinResult<Group> {
    let response = client
        .call(
            Request::new(methods::GROUP_GET, json!({ "id": id })),
            timeout,
        )
        .await?;
    let result = response
        .result
        .ok_or_else(|| SkeinError::internal("group.get returned no result"))?;
    serde_json::from_value(result)
        .map_err(|error| SkeinError::internal(format!("invalid group.get result: {error}")))
}

async fn fetch_service(
    client: &IpcClient,
    timeout: Duration,
    id: &str,
) -> SkeinResult<ServiceSpec> {
    let response = client
        .call(
            Request::new(methods::SERVICE_GET, json!({ "id": id })),
            timeout,
        )
        .await?;
    let result = response
        .result
        .ok_or_else(|| SkeinError::internal("service.get returned no result"))?;
    serde_json::from_value(result)
        .map_err(|error| SkeinError::internal(format!("invalid service.get result: {error}")))
}

async fn fetch_forward(
    client: &IpcClient,
    timeout: Duration,
    id: &str,
) -> SkeinResult<ForwardView> {
    let response = client
        .call(
            Request::new(methods::FORWARD_GET, json!({ "id": id })),
            timeout,
        )
        .await?;
    let result = response
        .result
        .ok_or_else(|| SkeinError::internal("forward.get returned no result"))?;
    serde_json::from_value(result)
        .map_err(|error| SkeinError::internal(format!("invalid forward.get result: {error}")))
}

fn build_policy(args: &ServiceCreateArgs) -> Value {
    json!({
        "allowed_cidrs": args.allowed_cidrs,
        "denied_cidrs": args.denied_cidrs,
        "allowed_ports": args.allowed_ports,
        "denied_ports": args.denied_ports,
    })
}

fn parse_service_proxies(raw: &[String]) -> SkeinResult<Value> {
    let proxies = raw
        .iter()
        .map(|value| LoopbackServiceProxy::parse(value))
        .collect::<SkeinResult<Vec<_>>>()?;
    validate_service_proxies(&proxies)?;
    serde_json::to_value(proxies)
        .map_err(|error| SkeinError::internal(format!("serialize service proxies: {error}")))
}

fn build_service_create(args: &ServiceCreateArgs) -> SkeinResult<Value> {
    if let Some(file) = &args.file {
        return read_json_input(file);
    }
    let network_id = args
        .network_id
        .as_deref()
        .ok_or_else(|| SkeinError::validation("--network-id is required"))?;
    let name = args
        .name
        .as_deref()
        .ok_or_else(|| SkeinError::validation("--name is required"))?;
    let node_id = args
        .node_id
        .as_deref()
        .ok_or_else(|| SkeinError::validation("--node-id is required"))?;
    let protocol = args
        .protocol
        .ok_or_else(|| SkeinError::validation("--protocol is required"))?;
    let remote_virtual_ip = args
        .remote_virtual_ip
        .as_deref()
        .ok_or_else(|| SkeinError::validation("--remote-virtual-ip is required"))?;
    let remote_port = args
        .remote_port
        .ok_or_else(|| SkeinError::validation("--remote-port is required"))?;
    Ok(json!({
        "network_id": network_id,
        "name": name,
        "node_id": node_id,
        "protocol": protocol.as_str(),
        "remote_virtual_ip": remote_virtual_ip,
        "remote_port": remote_port,
        "policy": build_policy(args),
        "target_binding": match args.loopback_port {
            Some(loopback_port) => json!({
                "mode": "loopback_proxy",
                "loopback_port": loopback_port,
            }),
            None => json!({ "mode": "virtual_ip" }),
        },
    }))
}

async fn build_service_update(
    client: &IpcClient,
    timeout: Duration,
    args: &ServiceUpdateArgs,
) -> SkeinResult<Value> {
    let revision = match args.revision {
        Some(revision) => revision,
        None => fetch_service(client, timeout, &args.id).await?.revision,
    };
    let patch = if let Some(file) = &args.file {
        read_json_input(file)?
    } else {
        let has_policy = !args.allowed_cidrs.is_empty()
            || !args.denied_cidrs.is_empty()
            || !args.allowed_ports.is_empty()
            || !args.denied_ports.is_empty();
        let mut patch = Map::new();
        if let Some(name) = &args.name {
            patch.insert("name".to_owned(), json!(name));
        }
        if let Some(node_id) = &args.node_id {
            patch.insert("node_id".to_owned(), json!(node_id));
        }
        if let Some(protocol) = args.protocol {
            patch.insert("protocol".to_owned(), json!(protocol.as_str()));
        }
        if let Some(remote_virtual_ip) = &args.remote_virtual_ip {
            patch.insert("remote_virtual_ip".to_owned(), json!(remote_virtual_ip));
        }
        if let Some(remote_port) = args.remote_port {
            patch.insert("remote_port".to_owned(), json!(remote_port));
        }
        if has_policy {
            patch.insert(
                "policy".to_owned(),
                json!({
                    "allowed_cidrs": args.allowed_cidrs,
                    "denied_cidrs": args.denied_cidrs,
                    "allowed_ports": args.allowed_ports,
                    "denied_ports": args.denied_ports,
                }),
            );
        }
        if let Some(loopback_port) = args.loopback_port {
            patch.insert(
                "target_binding".to_owned(),
                json!({
                    "mode": "loopback_proxy",
                    "loopback_port": loopback_port,
                }),
            );
        } else if args.virtual_ip_target {
            patch.insert("target_binding".to_owned(), json!({ "mode": "virtual_ip" }));
        }
        if patch.is_empty() {
            return Err(SkeinError::validation(
                "service update requires at least one patch field or --file",
            ));
        }
        Value::Object(patch)
    };
    Ok(json!({
        "id": args.id,
        "expected_revision": revision,
        "patch": patch,
    }))
}

fn build_forward_create(args: &ForwardCreateArgs) -> SkeinResult<Value> {
    if let Some(file) = &args.file {
        return read_json_input(file);
    }
    let name = args
        .name
        .as_deref()
        .ok_or_else(|| SkeinError::validation("--name is required"))?;
    let service_id = args
        .service_id
        .as_deref()
        .ok_or_else(|| SkeinError::validation("--service-id is required"))?;
    let local_port = args
        .local_port
        .ok_or_else(|| SkeinError::validation("--local-port is required"))?;
    Ok(json!({
        "name": name,
        "service_id": service_id,
        "bind_address": args.bind_address,
        "local_port": local_port,
        "max_connections": args.max_connections,
        "idle_timeout_ms": args.idle_timeout_ms,
        "allow_non_loopback": args.allow_non_loopback,
    }))
}

async fn build_forward_update(
    client: &IpcClient,
    timeout: Duration,
    args: &ForwardUpdateArgs,
) -> SkeinResult<Value> {
    let revision = match args.revision {
        Some(revision) => revision,
        None => {
            fetch_forward(client, timeout, &args.id)
                .await?
                .spec
                .revision
        }
    };
    let patch = if let Some(file) = &args.file {
        read_json_input(file)?
    } else {
        let mut patch = Map::new();
        if let Some(name) = &args.name {
            patch.insert("name".to_owned(), json!(name));
        }
        if let Some(service_id) = &args.service_id {
            patch.insert("service_id".to_owned(), json!(service_id));
        }
        if let Some(bind_address) = &args.bind_address {
            patch.insert("bind_address".to_owned(), json!(bind_address));
        }
        if let Some(local_port) = args.local_port {
            patch.insert("local_port".to_owned(), json!(local_port));
        }
        if let Some(max_connections) = args.max_connections {
            patch.insert("max_connections".to_owned(), json!(max_connections));
        }
        if let Some(idle_timeout_ms) = args.idle_timeout_ms {
            patch.insert("idle_timeout_ms".to_owned(), json!(idle_timeout_ms));
        }
        if args.allow_non_loopback {
            patch.insert("allow_non_loopback".to_owned(), json!(true));
        }
        if patch.is_empty() {
            return Err(SkeinError::validation(
                "forward update requires at least one patch field or --file",
            ));
        }
        Value::Object(patch)
    };
    Ok(json!({
        "id": args.id,
        "expected_revision": revision,
        "patch": patch,
    }))
}

fn build_session_open(args: &SessionOpenArgs) -> Value {
    let mut params = Map::new();
    if args.local {
        params.insert("kind".to_owned(), json!("local"));
        if let Some(shell) = &args.shell {
            params.insert("shell".to_owned(), json!(shell));
        }
        if let Some(cwd) = &args.cwd {
            params.insert("cwd".to_owned(), json!(cwd));
        }
        if !args.args.is_empty() {
            params.insert("args".to_owned(), json!(args.args));
        }
    } else if let Some(host_id) = &args.host_id {
        params.insert("host_id".to_owned(), json!(host_id));
    }
    params.insert("cols".to_owned(), json!(args.cols));
    params.insert("rows".to_owned(), json!(args.rows));
    params.insert("term".to_owned(), json!(args.term));
    params.insert(
        "output_buffer_bytes".to_owned(),
        json!(args.output_buffer_bytes),
    );
    params.insert("pixel_width".to_owned(), json!(args.pixel_width));
    params.insert("pixel_height".to_owned(), json!(args.pixel_height));
    if let Some(encoding) = &args.encoding {
        params.insert("encoding".to_owned(), json!(encoding));
    }
    Value::Object(params)
}

fn build_session_read(args: &SessionReadArgs) -> Value {
    let mut params = Map::new();
    params.insert("id".to_owned(), json!(args.id));
    if let Some(offset) = args.offset {
        params.insert("offset".to_owned(), json!(offset));
    }
    if let Some(max_bytes) = args.max_bytes {
        params.insert("max_bytes".to_owned(), json!(max_bytes));
    }
    Value::Object(params)
}

fn build_session_send(args: &SessionSendArgs) -> SkeinResult<Value> {
    let data = match (&args.data, &args.file) {
        (Some(data), None) => data.clone(),
        (None, Some(file)) => read_text_input(file)?,
        _ => {
            return Err(SkeinError::validation(
                "session send requires exactly one of --data or --file",
            ));
        }
    };
    Ok(json!({ "id": args.id, "data": data }))
}

fn build_session_resize(args: &SessionResizeArgs) -> Value {
    json!({
        "id": args.id,
        "cols": args.cols,
        "rows": args.rows,
        "pixel_width": args.pixel_width,
        "pixel_height": args.pixel_height,
    })
}

fn build_exec_command(args: &ExecArgs) -> SkeinResult<String> {
    let command = match (&args.command, args.args.is_empty()) {
        (Some(_), true) if args.shell_escape => {
            return Err(SkeinError::validation(
                "--shell-escape only applies to trailing `-- <args...>`; use --command for a complete shell command",
            ));
        }
        (Some(command), true) => command.clone(),
        (None, false) if args.shell_escape => args
            .args
            .iter()
            .map(|arg| posix_shell_quote(arg))
            .collect::<Vec<_>>()
            .join(" "),
        (None, false) => args.args.join(" "),
        _ => {
            return Err(SkeinError::validation(
                "exec requires either --command or trailing arguments after `--`",
            ));
        }
    };
    if command.trim().is_empty() {
        return Err(SkeinError::validation("exec command must not be empty"));
    }
    Ok(command)
}

fn posix_shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "_@%+=:,./-".contains(ch))
    {
        return arg.to_owned();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

fn insert_exec_options(params: &mut Map<String, Value>, args: &ExecArgs, command: &str) {
    params.insert("command".to_owned(), json!(command));
    if let Some(timeout_ms) = args.exec_timeout_ms {
        params.insert("timeout_ms".to_owned(), json!(timeout_ms));
    }
    if let Some(max_output_bytes) = args.max_output_bytes {
        params.insert("max_output_bytes".to_owned(), json!(max_output_bytes));
    }
    if let Some(encoding) = &args.encoding {
        params.insert("encoding".to_owned(), json!(encoding));
    }
}

fn build_exec_params(args: &ExecArgs) -> SkeinResult<Value> {
    let command = build_exec_command(args)?;
    let mut params = Map::new();
    match (&args.host, &args.session) {
        (Some(host), None) => {
            params.insert("host_id".to_owned(), json!(host));
        }
        (None, Some(session)) => {
            params.insert("session_id".to_owned(), json!(session));
        }
        _ => {
            return Err(SkeinError::validation(
                "exec requires exactly one of --host or --session",
            ));
        }
    }
    insert_exec_options(&mut params, args, &command);
    Ok(Value::Object(params))
}

fn build_host_export_params(args: &HostExportArgs) -> Value {
    let mut params = Map::new();
    if !args.hosts.is_empty() {
        params.insert("host_ids".to_owned(), json!(args.hosts));
    }
    if let Some(group) = &args.group {
        params.insert("group_id".to_owned(), json!(group));
    }
    if !args.tags.is_empty() {
        params.insert("tags".to_owned(), json!(args.tags));
    }
    Value::Object(params)
}

fn insert_sftp_common(
    params: &mut Map<String, Value>,
    max_bytes: Option<u64>,
    chunk_size_bytes: Option<u32>,
    verify: Option<TransferVerifyArg>,
    resume: bool,
    no_overwrite: bool,
    rate_limit_bps: Option<u64>,
) {
    if let Some(value) = max_bytes {
        params.insert("max_bytes".to_owned(), json!(value));
    }
    if let Some(value) = chunk_size_bytes {
        params.insert("chunk_size_bytes".to_owned(), json!(value));
    }
    if let Some(value) = verify {
        params.insert("verify".to_owned(), json!(value.as_str()));
    }
    params.insert("resume".to_owned(), json!(resume));
    params.insert("overwrite".to_owned(), json!(!no_overwrite));
    if let Some(value) = rate_limit_bps {
        params.insert("rate_limit_bps".to_owned(), json!(value));
    }
}

fn build_sftp_put_params(args: &SftpPutArgs) -> SkeinResult<Value> {
    let mut params = Map::new();
    match (&args.host, &args.session) {
        (Some(host), None) => {
            params.insert("host_id".to_owned(), json!(host));
        }
        (None, Some(session)) => {
            params.insert("session_id".to_owned(), json!(session));
        }
        _ => {
            return Err(SkeinError::validation(
                "sftp put requires exactly one of --host or --session",
            ));
        }
    }
    params.insert("local_path".to_owned(), json!(args.local_path));
    params.insert("remote_path".to_owned(), json!(args.remote_path));
    insert_sftp_common(
        &mut params,
        args.max_bytes,
        args.chunk_size_bytes,
        args.verify,
        args.resume,
        args.no_overwrite,
        args.rate_limit_bps,
    );
    Ok(Value::Object(params))
}

fn build_sftp_list_params(args: &SftpListArgs) -> SkeinResult<Value> {
    let mut params = Map::new();
    match (&args.host, &args.session) {
        (Some(host), None) => {
            params.insert("host_id".to_owned(), json!(host));
        }
        (None, Some(session)) => {
            params.insert("session_id".to_owned(), json!(session));
        }
        _ => {
            return Err(SkeinError::validation(
                "sftp ls requires exactly one of --host or --session",
            ));
        }
    }
    params.insert("path".to_owned(), json!(args.path));
    if let Some(max_entries) = args.max_entries {
        params.insert("max_entries".to_owned(), json!(max_entries));
    }
    if let Some(timeout_ms) = args.list_timeout_ms {
        params.insert("timeout_ms".to_owned(), json!(timeout_ms));
    }
    Ok(Value::Object(params))
}

fn build_sftp_get_params(args: &SftpGetArgs) -> SkeinResult<Value> {
    let mut params = Map::new();
    match (&args.host, &args.session) {
        (Some(host), None) => {
            params.insert("host_id".to_owned(), json!(host));
        }
        (None, Some(session)) => {
            params.insert("session_id".to_owned(), json!(session));
        }
        _ => {
            return Err(SkeinError::validation(
                "sftp get requires exactly one of --host or --session",
            ));
        }
    }
    params.insert("remote_path".to_owned(), json!(args.remote_path));
    params.insert("local_path".to_owned(), json!(args.local_path));
    insert_sftp_common(
        &mut params,
        args.max_bytes,
        args.chunk_size_bytes,
        args.verify,
        args.resume,
        args.no_overwrite,
        args.rate_limit_bps,
    );
    Ok(Value::Object(params))
}

fn build_audit_params(filter: &AuditFilterArgs, limit: u32, offset: u32) -> SkeinResult<Value> {
    let mut params = Map::new();
    if let Some(value) = &filter.method {
        params.insert("method".to_owned(), json!(value));
    }
    if let Some(value) = &filter.resource_type {
        params.insert("resource_type".to_owned(), json!(value));
    }
    if let Some(value) = &filter.resource_id {
        params.insert("resource_id".to_owned(), json!(value));
    }
    if let Some(value) = filter.outcome {
        params.insert("outcome".to_owned(), json!(value.as_str()));
    }
    if let Some(value) = &filter.actor {
        params.insert("actor".to_owned(), json!(value));
    }
    if let Some(value) = &filter.request_id {
        skein_types::RequestId::parse(value).map_err(|_| {
            SkeinError::validation("--request-id must be a valid req_<32 hex> identifier")
        })?;
        params.insert("request_id".to_owned(), json!(value));
    }
    for (name, value) in [("since", &filter.since), ("until", &filter.until)] {
        if let Some(value) = value {
            chrono::DateTime::parse_from_rfc3339(value).map_err(|_| {
                SkeinError::validation(format!("--{name} must be an RFC3339 timestamp"))
            })?;
            params.insert(name.to_owned(), json!(value));
        }
    }
    params.insert("limit".to_owned(), json!(limit));
    params.insert("offset".to_owned(), json!(offset));
    Ok(Value::Object(params))
}

fn write_output(output: Option<&str>, text: &str) -> SkeinResult<()> {
    match output {
        None | Some("-") => std::io::stdout()
            .write_all(text.as_bytes())
            .and_then(|_| std::io::stdout().flush())
            .map_err(|error| SkeinError::unavailable(format!("cannot write stdout: {error}"))),
        Some(path) => write_file_atomic(path, text),
    }
}

fn write_file_atomic(path: &str, text: &str) -> SkeinResult<()> {
    let target = std::path::Path::new(path);
    let parent = target.parent().unwrap_or_else(|| std::path::Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("skein-output");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!(".{file_name}.tmp-{}-{nanos}", std::process::id()));
    let result = (|| -> SkeinResult<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|error| {
                SkeinError::invalid_request(format!(
                    "cannot create temporary output {}: {error}",
                    temp.display()
                ))
            })?;
        file.write_all(text.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|error| {
                SkeinError::unavailable(format!(
                    "cannot write temporary output {}: {error}",
                    temp.display()
                ))
            })?;
        drop(file);
        #[cfg(windows)]
        if target.exists() {
            std::fs::remove_file(target).map_err(|error| {
                SkeinError::invalid_request(format!(
                    "cannot replace output {}: {error}",
                    target.display()
                ))
            })?;
        }
        std::fs::rename(&temp, target).map_err(|error| {
            SkeinError::invalid_request(format!(
                "cannot install output {}: {error}",
                target.display()
            ))
        })
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn read_stdin_bytes() -> SkeinResult<Vec<u8>> {
    let mut buffer = Vec::new();
    std::io::stdin()
        .read_to_end(&mut buffer)
        .map_err(|error| SkeinError::invalid_request(format!("cannot read stdin: {error}")))?;
    Ok(buffer)
}

fn read_stdin_utf8() -> SkeinResult<String> {
    String::from_utf8(read_stdin_bytes()?)
        .map_err(|_| SkeinError::invalid_request("stdin must be valid UTF-8"))
}

fn read_passphrase(passphrase_file: Option<&str>) -> SkeinResult<String> {
    let mut passphrase = match passphrase_file {
        Some(path) => std::fs::read_to_string(path).map_err(|error| {
            SkeinError::invalid_request(format!("cannot read passphrase file `{path}`: {error}"))
        })?,
        None => read_stdin_utf8()?,
    };
    if passphrase.ends_with('\n') {
        passphrase.pop();
        if passphrase.ends_with('\r') {
            passphrase.pop();
        }
    }
    if passphrase.is_empty() {
        return Err(SkeinError::validation(
            "credential bundle passphrase must not be empty",
        ));
    }
    Ok(passphrase)
}

fn read_text_input(file: &str) -> SkeinResult<String> {
    let bytes = if file == "-" {
        read_stdin_bytes()?
    } else {
        std::fs::read(file)
            .map_err(|error| SkeinError::invalid_request(format!("cannot read {file}: {error}")))?
    };
    String::from_utf8(bytes)
        .map_err(|_| SkeinError::invalid_request(format!("{file} must be valid UTF-8")))
}

fn insert_ssh_preferences(
    map: &mut Map<String, Value>,
    kex: &[String],
    ciphers: &[String],
    macs: &[String],
    host_keys: &[String],
) {
    if kex.is_empty() && ciphers.is_empty() && macs.is_empty() && host_keys.is_empty() {
        return;
    }
    let mut preferences = Map::new();
    if !kex.is_empty() {
        preferences.insert("kex".to_owned(), json!(kex));
    }
    if !ciphers.is_empty() {
        preferences.insert("ciphers".to_owned(), json!(ciphers));
    }
    if !macs.is_empty() {
        preferences.insert("macs".to_owned(), json!(macs));
    }
    if !host_keys.is_empty() {
        preferences.insert("host_key_algorithms".to_owned(), json!(host_keys));
    }
    map.insert("ssh_algorithms".to_owned(), Value::Object(preferences));
}

fn build_host_create(args: &HostCreateArgs) -> SkeinResult<Value> {
    if let Some(file) = &args.file {
        let value = read_json_input(file)?;
        if !value.is_object() {
            return Err(SkeinError::invalid_request(
                "--file for host create must contain a JSON object",
            ));
        }
        return Ok(value);
    }

    let name = args
        .name
        .as_deref()
        .ok_or_else(|| SkeinError::validation("--name is required without --file"))?;
    let hostname = args
        .hostname
        .as_deref()
        .ok_or_else(|| SkeinError::validation("--hostname is required without --file"))?;
    let username = args
        .username
        .as_deref()
        .ok_or_else(|| SkeinError::validation("--username is required without --file"))?;
    let mut params = Map::new();
    params.insert("name".to_owned(), json!(name));
    params.insert("hostname".to_owned(), json!(hostname));
    params.insert("username".to_owned(), json!(username));
    if let Some(port) = args.port {
        params.insert("port".to_owned(), json!(port));
    }
    if let Some(description) = &args.description {
        params.insert("description".to_owned(), json!(description));
    }
    if let Some(group) = &args.group {
        params.insert("group_id".to_owned(), json!(group));
    }
    if !args.tags.is_empty() {
        params.insert("tags".to_owned(), json!(args.tags));
    }
    if let Some(credential_ref) = &args.credential_ref {
        params.insert("credential_ref".to_owned(), json!(credential_ref));
    }
    if let Some(network_node) = &args.network_node {
        params.insert("network_node_id".to_owned(), json!(network_node));
    }
    if let Some(proxy_url) = &args.proxy_url {
        params.insert("proxy_url".to_owned(), json!(proxy_url));
    }
    if let Some(proxy_credential_ref) = &args.proxy_credential_ref {
        params.insert(
            "proxy_credential_ref".to_owned(),
            json!(proxy_credential_ref),
        );
    }
    if !args.jump_hosts.is_empty() {
        params.insert("jump_host_ids".to_owned(), json!(args.jump_hosts));
    }
    if let Some(value) = args.connect_timeout_ms {
        params.insert("connect_timeout_ms".to_owned(), json!(value));
    }
    if let Some(value) = args.keepalive_interval_s {
        params.insert("keepalive_interval_s".to_owned(), json!(value));
    }
    if let Some(value) = args.keepalive_max_misses {
        params.insert("keepalive_max_misses".to_owned(), json!(value));
    }
    if let Some(encoding) = &args.encoding {
        params.insert("encoding".to_owned(), json!(encoding));
    }
    if let Some(policy) = args.host_key_policy {
        params.insert("host_key_policy".to_owned(), json!(policy.as_str()));
    }
    if let Some(path) = &args.known_hosts_path {
        params.insert("known_hosts_path".to_owned(), json!(path));
    }
    if let Some(pin) = &args.host_key_pin {
        params.insert("host_key_pin".to_owned(), json!(pin));
    }
    insert_ssh_preferences(
        &mut params,
        &args.ssh_kex,
        &args.ssh_ciphers,
        &args.ssh_macs,
        &args.ssh_host_keys,
    );
    if args.no_reconnect {
        params.insert("reconnect_enabled".to_owned(), json!(false));
    }
    if let Some(value) = args.reconnect_max_attempts {
        params.insert("reconnect_max_attempts".to_owned(), json!(value));
    }
    if let Some(value) = args.reconnect_initial_delay_ms {
        params.insert("reconnect_initial_delay_ms".to_owned(), json!(value));
    }
    if let Some(value) = args.reconnect_max_delay_ms {
        params.insert("reconnect_max_delay_ms".to_owned(), json!(value));
    }
    Ok(Value::Object(params))
}

async fn build_host_update(
    client: &IpcClient,
    timeout: Duration,
    args: &HostUpdateArgs,
) -> SkeinResult<Value> {
    let patch = if let Some(file) = &args.file {
        let value = read_json_input(file)?;
        if !value.is_object() {
            return Err(SkeinError::invalid_request(
                "--file for host update must contain a JSON patch object",
            ));
        }
        value
    } else {
        let mut patch = Map::new();
        if let Some(value) = &args.name {
            patch.insert("name".to_owned(), json!(value));
        }
        if let Some(value) = &args.hostname {
            patch.insert("hostname".to_owned(), json!(value));
        }
        if let Some(value) = args.port {
            patch.insert("port".to_owned(), json!(value));
        }
        if let Some(value) = &args.username {
            patch.insert("username".to_owned(), json!(value));
        }
        if args.clear_description {
            patch.insert("description".to_owned(), Value::Null);
        } else if let Some(value) = &args.description {
            patch.insert("description".to_owned(), json!(value));
        }
        if args.clear_group {
            patch.insert("group_id".to_owned(), Value::Null);
        } else if let Some(value) = &args.group {
            patch.insert("group_id".to_owned(), json!(value));
        }
        if args.clear_tags {
            patch.insert("tags".to_owned(), json!([]));
        } else if !args.tags.is_empty() {
            patch.insert("tags".to_owned(), json!(args.tags));
        }
        if args.clear_credential {
            patch.insert("credential_ref".to_owned(), Value::Null);
        } else if let Some(value) = &args.credential_ref {
            patch.insert("credential_ref".to_owned(), json!(value));
        }
        if args.clear_network_node {
            patch.insert("network_node_id".to_owned(), Value::Null);
        } else if let Some(value) = &args.network_node {
            patch.insert("network_node_id".to_owned(), json!(value));
        }
        if args.clear_proxy_url {
            patch.insert("proxy_url".to_owned(), Value::Null);
        } else if let Some(value) = &args.proxy_url {
            patch.insert("proxy_url".to_owned(), json!(value));
        }
        if args.clear_proxy_credential {
            patch.insert("proxy_credential_ref".to_owned(), Value::Null);
        } else if let Some(value) = &args.proxy_credential_ref {
            patch.insert("proxy_credential_ref".to_owned(), json!(value));
        }
        if args.clear_jump_hosts {
            patch.insert("jump_host_ids".to_owned(), json!([]));
        } else if !args.jump_hosts.is_empty() {
            patch.insert("jump_host_ids".to_owned(), json!(args.jump_hosts));
        }
        if let Some(value) = args.connect_timeout_ms {
            patch.insert("connect_timeout_ms".to_owned(), json!(value));
        }
        if let Some(value) = args.keepalive_interval_s {
            patch.insert("keepalive_interval_s".to_owned(), json!(value));
        }
        if let Some(value) = args.keepalive_max_misses {
            patch.insert("keepalive_max_misses".to_owned(), json!(value));
        }
        if let Some(value) = &args.encoding {
            patch.insert("encoding".to_owned(), json!(value));
        }
        if let Some(policy) = args.host_key_policy {
            patch.insert("host_key_policy".to_owned(), json!(policy.as_str()));
        }
        if args.clear_known_hosts {
            patch.insert("known_hosts_path".to_owned(), Value::Null);
        } else if let Some(value) = &args.known_hosts_path {
            patch.insert("known_hosts_path".to_owned(), json!(value));
        }
        if args.clear_host_key_pin {
            patch.insert("host_key_pin".to_owned(), Value::Null);
        } else if let Some(value) = &args.host_key_pin {
            patch.insert("host_key_pin".to_owned(), json!(value));
        }
        insert_ssh_preferences(
            &mut patch,
            &args.ssh_kex,
            &args.ssh_ciphers,
            &args.ssh_macs,
            &args.ssh_host_keys,
        );
        if args.no_reconnect {
            patch.insert("reconnect_enabled".to_owned(), json!(false));
        } else if args.reconnect {
            patch.insert("reconnect_enabled".to_owned(), json!(true));
        }
        if let Some(value) = args.reconnect_max_attempts {
            patch.insert("reconnect_max_attempts".to_owned(), json!(value));
        }
        if let Some(value) = args.reconnect_initial_delay_ms {
            patch.insert("reconnect_initial_delay_ms".to_owned(), json!(value));
        }
        if let Some(value) = args.reconnect_max_delay_ms {
            patch.insert("reconnect_max_delay_ms".to_owned(), json!(value));
        }
        if patch.is_empty() {
            return Err(SkeinError::validation(
                "host update requires --file or at least one field flag",
            ));
        }
        Value::Object(patch)
    };

    let expected_revision = match args.revision {
        Some(revision) => revision,
        None => fetch_host(client, timeout, &args.id).await?.revision,
    };
    Ok(json!({
        "id": args.id,
        "expected_revision": expected_revision,
        "patch": patch,
    }))
}

fn read_json_input(source: &str) -> SkeinResult<Value> {
    let text = if source == "-" {
        let mut buffer = String::new();
        std::io::stdin()
            .read_to_string(&mut buffer)
            .map_err(|error| SkeinError::invalid_request(format!("cannot read stdin: {error}")))?;
        buffer
    } else {
        std::fs::read_to_string(source).map_err(|error| {
            SkeinError::invalid_request(format!("cannot read {source}: {error}"))
        })?
    };
    serde_json::from_str(&text).map_err(|error| {
        SkeinError::invalid_request(format!("invalid JSON from {source}: {error}"))
    })
}

async fn run_batch(cli: &Cli, client: &IpcClient, args: &BatchArgs) -> i32 {
    let value = match read_json_input(&args.file) {
        Ok(value) => value,
        Err(error) => return emit_local_error(cli, error),
    };
    let params = match value {
        Value::Array(items) => json!({
            "operations": items,
            "stop_on_error": args.stop_on_error,
        }),
        Value::Object(mut object) => {
            if !object.contains_key("operations") {
                return emit_local_error(
                    cli,
                    SkeinError::invalid_request(
                        "batch --file object must contain an `operations` array",
                    ),
                );
            }
            let file_stop = object
                .get("stop_on_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            object.insert(
                "stop_on_error".to_owned(),
                json!(file_stop || args.stop_on_error),
            );
            Value::Object(object)
        }
        _ => {
            return emit_local_error(
                cli,
                SkeinError::invalid_request(
                    "batch --file must contain a JSON array or an object with `operations`",
                ),
            );
        }
    };
    let request = request_with_flags(cli, methods::BATCH_EXECUTE, params);
    let response = match client
        .call_raw(request, Duration::from_millis(cli.timeout_ms))
        .await
    {
        Ok(response) => response,
        Err(error) => return emit_local_error(cli, error),
    };
    let mut exit_code = render_response(&response, OutputShape::Batch, cli.json);
    if response.ok
        && exit_code == 0
        && let Some(result) = &response.result
        && let Ok(batch) = serde_json::from_value::<BatchResult>(result.clone())
        && let Some(first_failure) = batch.items.iter().find(|item| !item.ok)
    {
        exit_code = first_failure
            .error
            .as_ref()
            .map(|error| error.code.exit_code())
            .unwrap_or(1);
    }
    exit_code
}

async fn run_events(cli: &Cli, client: &IpcClient, args: &EventsArgs) -> i32 {
    let (subscription, mut events) = match client
        .subscribe_events(args.topics.clone(), Duration::from_millis(cli.timeout_ms))
        .await
    {
        Ok(value) => value,
        Err(error) => return emit_local_error(cli, error),
    };
    // The acknowledgement always goes to stderr so stdout remains pure NDJSON
    // in --json mode while callers can still detect subscription readiness.
    eprintln!(
        "Subscribed {} (topics: {})",
        subscription.subscription_id,
        if subscription.topics.is_empty() {
            "*".to_owned()
        } else {
            subscription.topics.join(", ")
        }
    );

    let mut emitted = 0_u32;
    let limit = args.limit.unwrap_or(0);
    let mut cursor = args.after_seq.unwrap_or(0);

    if args.after_seq.is_some() {
        match replay_to_cursor(
            cli,
            client,
            cursor,
            &args.topics,
            limit,
            &mut emitted,
            &mut cursor,
        )
        .await
        {
            Ok(true) => return 0,
            Ok(false) => {}
            Err(error) => return emit_local_error(cli, error),
        }
    }

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                return 0;
            }
            received = events.recv() => {
                match received {
                    Ok(event) => {
                        if args.after_seq.is_some() && !event.ephemeral {
                            if event.seq <= cursor {
                                continue;
                            }
                            if args.topics.is_empty() && event.seq > cursor.saturating_add(1) {
                                match replay_to_cursor(
                                    cli,
                                    client,
                                    cursor,
                                    &args.topics,
                                    limit,
                                    &mut emitted,
                                    &mut cursor,
                                )
                                .await
                                {
                                    Ok(true) => return 0,
                                    Ok(false) => {}
                                    Err(error) => return emit_local_error(cli, error),
                                }
                                if event.seq <= cursor {
                                    continue;
                                }
                                if event.seq > cursor.saturating_add(1) {
                                    let error = SkeinError::new(
                                        ErrorCode::Conflict,
                                        "event stream gap could not be filled from replay",
                                    )
                                    .with_details(json!({
                                        "cursor": cursor,
                                        "next_seq": event.seq,
                                    }));
                                    return emit_local_error(cli, error);
                                }
                            }
                            cursor = event.seq;
                        }
                        emit_event(&event, cli.json);
                        emitted = emitted.saturating_add(1);
                        if limit > 0 && emitted >= limit {
                            return 0;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        if !cli.json {
                            eprintln!("warning: event subscriber lagged by {skipped} events");
                        }
                        if args.after_seq.is_some() {
                            match replay_to_cursor(
                                cli,
                                client,
                                cursor,
                                &args.topics,
                                limit,
                                &mut emitted,
                                &mut cursor,
                            )
                            .await
                            {
                                Ok(true) => return 0,
                                Ok(false) => {}
                                Err(error) => return emit_local_error(cli, error),
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        let error = SkeinError::unavailable("event stream closed by daemon")
                            .with_retryable(true);
                        return emit_local_error(cli, error);
                    }
                }
            }
        }
    }
}

async fn replay_to_cursor(
    cli: &Cli,
    client: &IpcClient,
    after_seq: u64,
    topics: &[String],
    limit: u32,
    emitted: &mut u32,
    cursor: &mut u64,
) -> SkeinResult<bool> {
    const REPLAY_PAGE: u32 = 1_000;
    let mut page_after = after_seq;
    loop {
        let remaining = if limit == 0 {
            REPLAY_PAGE
        } else {
            limit.saturating_sub(*emitted).clamp(1, REPLAY_PAGE)
        };
        let replay = fetch_replay(
            client,
            page_after,
            topics,
            remaining,
            Duration::from_millis(cli.timeout_ms),
        )
        .await?;
        if replay.resync_required {
            return Err(SkeinError::new(
                ErrorCode::Conflict,
                format!(
                    "event cursor {} is older than retained history; full resource resync is required",
                    page_after
                ),
            )
            .with_details(json!({
                "requested_after_seq": replay.requested_after_seq,
                "oldest_available_seq": replay.oldest_available_seq,
                "latest_seq": replay.latest_seq,
                "resync_required": true,
            })));
        }
        for event in &replay.events {
            if !event.ephemeral && event.seq <= *cursor {
                continue;
            }
            emit_event(event, cli.json);
            if !event.ephemeral {
                *cursor = event.seq;
            }
            *emitted = emitted.saturating_add(1);
            if limit > 0 && *emitted >= limit {
                return Ok(true);
            }
        }
        if replay.has_more {
            if replay.next_after_seq <= page_after {
                return Err(SkeinError::internal(
                    "event.replay pagination made no progress",
                ));
            }
            page_after = replay.next_after_seq;
            continue;
        }
        *cursor = (*cursor).max(replay.latest_seq);
        return Ok(false);
    }
}

async fn fetch_replay(
    client: &IpcClient,
    after_seq: u64,
    topics: &[String],
    limit: u32,
    timeout: Duration,
) -> SkeinResult<EventReplayResult> {
    let params = serde_json::to_value(EventReplayParams {
        after_seq,
        topics: topics.to_vec(),
        limit: Some(limit),
    })
    .map_err(|error| SkeinError::internal(format!("serialize event.replay params: {error}")))?;
    let response = client
        .call(Request::new(methods::EVENT_REPLAY, params), timeout)
        .await?;
    let result = response
        .result
        .ok_or_else(|| SkeinError::internal("event.replay returned no result"))?;
    serde_json::from_value(result)
        .map_err(|error| SkeinError::internal(format!("invalid event.replay result: {error}")))
}

enum AuditSink {
    Stdout(std::io::Stdout),
    Temp {
        file: std::fs::File,
        temp: std::path::PathBuf,
        target: std::path::PathBuf,
    },
}

impl AuditSink {
    fn create(output: Option<&str>) -> SkeinResult<Self> {
        match output {
            None | Some("-") => Ok(Self::Stdout(std::io::stdout())),
            Some(raw) => {
                let target = std::path::PathBuf::from(raw);
                let parent = target.parent().unwrap_or_else(|| std::path::Path::new("."));
                let name = target
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("skein-audit");
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|value| value.as_nanos())
                    .unwrap_or(0);
                let temp = parent.join(format!(".{name}.tmp-{}-{nanos}", std::process::id()));
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temp)
                    .map_err(|error| {
                        SkeinError::invalid_request(format!(
                            "cannot create audit export file {}: {error}",
                            temp.display()
                        ))
                    })?;
                Ok(Self::Temp { file, temp, target })
            }
        }
    }

    fn write_line(&mut self, line: &str) -> SkeinResult<()> {
        let result = match self {
            Self::Stdout(stdout) => stdout
                .write_all(line.as_bytes())
                .and_then(|_| stdout.write_all(b"\n")),
            Self::Temp { file, .. } => file
                .write_all(line.as_bytes())
                .and_then(|_| file.write_all(b"\n")),
        };
        result
            .map_err(|error| SkeinError::unavailable(format!("cannot write audit export: {error}")))
    }

    fn finish(self) -> SkeinResult<()> {
        match self {
            Self::Stdout(mut stdout) => stdout.flush().map_err(|error| {
                SkeinError::unavailable(format!("cannot flush audit export: {error}"))
            }),
            Self::Temp {
                mut file,
                temp,
                target,
            } => {
                file.flush()
                    .and_then(|_| file.sync_all())
                    .map_err(|error| {
                        SkeinError::unavailable(format!(
                            "cannot finalize audit export {}: {error}",
                            temp.display()
                        ))
                    })?;
                drop(file);
                #[cfg(windows)]
                if target.exists() {
                    std::fs::remove_file(&target).map_err(|error| {
                        SkeinError::invalid_request(format!(
                            "cannot replace audit export {}: {error}",
                            target.display()
                        ))
                    })?;
                }
                std::fs::rename(&temp, &target).map_err(|error| {
                    let _ = std::fs::remove_file(&temp);
                    SkeinError::invalid_request(format!(
                        "cannot install audit export {}: {error}",
                        target.display()
                    ))
                })
            }
        }
    }

    fn abort(self) {
        if let Self::Temp { file, temp, .. } = self {
            drop(file);
            let _ = std::fs::remove_file(temp);
        }
    }
}

async fn run_audit_export(
    cli: &Cli,
    client: &IpcClient,
    filter: &AuditFilterArgs,
    output: Option<&str>,
    total_limit: Option<u32>,
) -> i32 {
    const PAGE_SIZE: u32 = 1_000;
    let mut sink = match AuditSink::create(output) {
        Ok(sink) => sink,
        Err(error) => return emit_local_error(cli, error),
    };
    let mut effective_filter = filter.clone();
    if effective_filter.until.is_none() {
        effective_filter.until = Some(chrono::Utc::now().to_rfc3339());
    }
    let mut offset = 0_u32;
    let mut exported = 0_u32;
    loop {
        if total_limit.is_some_and(|max| exported >= max) {
            break;
        }
        let remaining = total_limit.map(|max| max.saturating_sub(exported));
        let page_limit = remaining
            .map(|value| value.min(PAGE_SIZE))
            .unwrap_or(PAGE_SIZE)
            .max(1);
        let params = match build_audit_params(&effective_filter, page_limit, offset) {
            Ok(params) => params,
            Err(error) => {
                sink.abort();
                return emit_local_error(cli, error);
            }
        };
        let request = Request::new(methods::AUDIT_EXPORT, params);
        let response = match client
            .call_raw(request, Duration::from_millis(cli.timeout_ms))
            .await
        {
            Ok(response) => response,
            Err(error) => {
                sink.abort();
                return emit_local_error(cli, error);
            }
        };
        if !response.ok {
            sink.abort();
            return render_response(&response, OutputShape::AuditList, cli.json);
        }
        let list: AuditList = match response
            .result
            .ok_or_else(|| SkeinError::internal("audit.export returned no result"))
            .and_then(|value| {
                serde_json::from_value(value).map_err(|error| {
                    SkeinError::internal(format!("invalid audit.export result: {error}"))
                })
            }) {
            Ok(list) => list,
            Err(error) => {
                sink.abort();
                return emit_local_error(cli, error);
            }
        };
        for item in &list.items {
            let line = match serde_json::to_string(item) {
                Ok(line) => line,
                Err(error) => {
                    sink.abort();
                    return emit_local_error(
                        cli,
                        SkeinError::internal(format!("serialize audit record: {error}")),
                    );
                }
            };
            if let Err(error) = sink.write_line(&line) {
                sink.abort();
                return emit_local_error(cli, error);
            }
            exported = exported.saturating_add(1);
            if total_limit.is_some_and(|max| exported >= max) {
                break;
            }
        }
        if list.items.is_empty() || total_limit.is_some_and(|max| exported >= max) {
            break;
        }
        offset = offset.saturating_add(list.items.len() as u32);
        if offset >= list.total {
            break;
        }
    }
    match sink.finish() {
        Ok(()) => 0,
        Err(error) => emit_local_error(cli, error),
    }
}

fn emit_event(event: &EventEnvelope, json: bool) {
    if json {
        if let Ok(line) = serde_json::to_string(event) {
            println!("{line}");
            let _ = std::io::stdout().flush();
        }
    } else {
        println!(
            "[{}] {} {}{}",
            event.seq,
            event.topic,
            event.resource_id.as_deref().unwrap_or("-"),
            if event.payload.is_null() {
                String::new()
            } else {
                format!(
                    " {}",
                    serde_json::to_string(&event.payload).unwrap_or_default()
                )
            }
        );
    }
}

fn emit_local_error(cli: &Cli, error: SkeinError) -> i32 {
    let exit_code = error.code.exit_code();
    if cli.json {
        print_json(&json!({
            "ok": false,
            "error": &error,
        }));
    } else {
        eprintln!("error[{}]: {}", error.code, error.message);
        if let Some(details) = &error.details {
            eprintln!("details: {details}");
        }
    }
    exit_code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn posix_shell_quote_preserves_safe_words_and_quotes_specials() {
        assert_eq!(posix_shell_quote("simple/path-1"), "simple/path-1");
        assert_eq!(posix_shell_quote("hello world"), "'hello world'");
        assert_eq!(posix_shell_quote("it's"), "'it'\\''s'");
        assert_eq!(posix_shell_quote(""), "''");
    }

    #[test]
    fn exec_exit_code_passes_remote_status_and_maps_operation_errors() {
        let operation: Operation = serde_json::from_value(json!({
            "id": "op_0193c5e0d4b27f3a8b1c5e9f6a2d4b70",
            "kind": "exec",
            "status": "succeeded",
            "created_at": "2026-01-01T00:00:00Z",
            "result": {
                "exit_status": 3,
                "stdout": "",
                "stderr": "",
                "stdout_bytes": 0,
                "stderr_bytes": 0,
                "stdout_truncated": false,
                "stderr_truncated": false,
                "truncated": false,
                "duration_ms": 1,
                "encoding": "utf-8"
            }
        }))
        .unwrap();
        assert_eq!(exec_exit_code_for_operation(&operation), 3);

        let failed: Operation = serde_json::from_value(json!({
            "id": "op_0193c5e0d4b27f3a8b1c5e9f6a2d4b70",
            "kind": "exec",
            "status": "failed",
            "created_at": "2026-01-01T00:00:00Z",
            "error": {
                "code": "timeout",
                "message": "exec timed out",
                "retryable": false
            }
        }))
        .unwrap();
        assert_eq!(exec_exit_code_for_operation(&failed), 7);

        let cancelled: Operation = serde_json::from_value(json!({
            "id": "op_0193c5e0d4b27f3a8b1c5e9f6a2d4b70",
            "kind": "exec",
            "status": "cancelled",
            "created_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert_eq!(exec_exit_code_for_operation(&cancelled), 8);
    }

    #[test]
    fn recursive_local_tree_is_sorted_and_includes_empty_directories() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir_all(directory.path().join("b/nested")).unwrap();
        fs::create_dir_all(directory.path().join("a-empty")).unwrap();
        fs::write(directory.path().join("z.txt"), b"z").unwrap();
        fs::write(directory.path().join("a.txt"), b"a").unwrap();
        fs::write(directory.path().join("b/nested/file.txt"), b"n").unwrap();
        let tree = collect_local_tree(directory.path()).unwrap();
        assert_eq!(
            tree.files,
            vec![
                PathBuf::from("a.txt"),
                PathBuf::from("b/nested/file.txt"),
                PathBuf::from("z.txt")
            ]
        );
        assert!(tree.directories.contains(&PathBuf::from("a-empty")));
        assert!(tree.directories.contains(&PathBuf::from("b/nested")));
    }

    #[test]
    fn remote_path_joining_handles_roots_and_relative_children() {
        assert_eq!(join_remote_path("/srv/app/", "bin/run"), "/srv/app/bin/run");
        assert_eq!(join_remote_path("/", "srv/app"), "/srv/app");
        assert_eq!(join_remote_path("relative", "child"), "relative/child");
        assert_eq!(join_remote_path("/srv", ""), "/srv");
    }

    #[test]
    fn strip_session_read_ansi_updates_data_bytes_but_not_offsets() {
        let mut response: Response = serde_json::from_value(json!({
            "id": "req_0193c5e0d4b27f3a8b1c5e9f6a2d4b70",
            "ok": true,
            "result": {
                "session_id": "ses_0193c5e0d4b27f3a8b1c5e9f6a2d4b70",
                "offset": 4,
                "next_offset": 21,
                "oldest_offset": 0,
                "latest_offset": 21,
                "data": "\u{1b}[?1034hhello",
                "bytes": 13,
                "encoding": "utf-8",
                "truncated": false
            },
            "meta": {
                "server_version": "0.1.2",
                "protocol_version": 1,
                "duration_ms": 0,
                "dry_run": false,
                "idempotent_replay": false
            }
        }))
        .unwrap();
        strip_session_read_ansi(&mut response);
        let result = response.result.unwrap();
        assert_eq!(result["data"], "hello");
        assert_eq!(result["bytes"], 5);
        assert_eq!(result["next_offset"], 21);
    }

    #[test]
    fn recursive_get_rejects_unsafe_remote_entry_names() {
        let root = Path::new("dest");
        for name in [
            "", ".", "..", "..\\x", "\\x", "C:x", "C:\\x", "a\\b", "../x", "a/b", "a:b", "a\0b",
        ] {
            assert!(
                !is_safe_recursive_entry_name(name),
                "name should be rejected: {name:?}"
            );
            let error = recursive_local_child(root, root, name).unwrap_err();
            assert_eq!(error.code, ErrorCode::ValidationFailed);
        }
        assert!(is_safe_recursive_entry_name("ok.txt"));
        assert_eq!(
            recursive_local_child(root, root, "ok.txt").unwrap(),
            root.join("ok.txt")
        );
        assert!(
            recursive_local_child(root, Path::new("other"), "ok.txt").is_err(),
            "local directory outside root must be rejected"
        );
    }
}
