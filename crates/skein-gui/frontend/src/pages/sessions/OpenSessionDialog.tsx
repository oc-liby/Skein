import { useMemo, useState } from "react";
import { Search, Server, SquareTerminal } from "lucide-react";
import { errorMessage } from "../../api/client";
import { daemonApi } from "../../api/daemon";
import type { Host, Session } from "../../api/types";
import {
  Field,
  InlineError,
  Modal,
  StatusBadge,
} from "../../components/ui";
import { useI18n } from "../../i18n";
import { ENCODINGS } from "../../utils/hostForm";
import { newIdempotencyKey } from "../../utils/ids";
import {
  DEFAULT_LOCAL_SESSION,
  defaultLocalSessionParams,
} from "../../utils/sessionTarget";

const BUFFER_OPTIONS = [
  { label: "64 KiB", value: 65_536 },
  { label: "256 KiB", value: 262_144 },
  { label: "1 MiB", value: 1_048_576 },
  { label: "4 MiB", value: 4_194_304 },
  { label: "16 MiB", value: 16_777_216 },
];

type TargetKind = "ssh" | "local";

export function OpenSessionDialog({
  hosts,
  initialHostId,
  onClose,
  onOpened,
  onManageHosts,
}: {
  hosts: Host[];
  initialHostId?: string | null;
  onClose: () => void;
  onOpened: (session: Session) => void;
  onManageHosts: () => void;
}) {
  const { t } = useI18n();
  const [targetKind, setTargetKind] = useState<TargetKind>(
    initialHostId || hosts.length > 0 ? "ssh" : "local",
  );
  const [search, setSearch] = useState("");
  const [selectedHostId, setSelectedHostId] = useState(
    initialHostId ?? hosts[0]?.id ?? "",
  );
  const [shell, setShell] = useState("");
  const [cwd, setCwd] = useState("");
  const [encoding, setEncoding] = useState("host");
  const [cols, setCols] = useState(String(DEFAULT_LOCAL_SESSION.cols));
  const [rows, setRows] = useState(String(DEFAULT_LOCAL_SESSION.rows));
  const [bufferBytes, setBufferBytes] = useState(
    String(DEFAULT_LOCAL_SESSION.output_buffer_bytes),
  );
  const [error, setError] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);

  const filtered = useMemo(() => {
    const query = search.trim().toLowerCase();
    if (!query) return hosts;
    return hosts.filter((host) => {
      return (
        host.name.toLowerCase().includes(query) ||
        host.hostname.toLowerCase().includes(query) ||
        host.username.toLowerCase().includes(query) ||
        host.tags.some((tag) => tag.toLowerCase().includes(query))
      );
    });
  }, [hosts, search]);

  const selectedHost = hosts.find((host) => host.id === selectedHostId) ?? null;

  const switchTarget = (next: TargetKind) => {
    setTargetKind(next);
    setError(null);
    if (next === "local" && encoding === "host") {
      setEncoding("utf-8");
    }
  };

  const handleOpen = async () => {
    if (targetKind === "ssh" && !selectedHost) {
      setError(t("sessions.noHosts"));
      return;
    }
    const parsedCols = Number(cols);
    const parsedRows = Number(rows);
    if (
      !Number.isInteger(parsedCols) ||
      !Number.isInteger(parsedRows) ||
      parsedCols < 1 ||
      parsedCols > 1000 ||
      parsedRows < 1 ||
      parsedRows > 1000
    ) {
      setError(t("validation.terminalSize"));
      return;
    }
    setStarting(true);
    setError(null);
    try {
      const trimmedShell = shell.trim();
      const trimmedCwd = cwd.trim();
      const session =
        targetKind === "local"
          ? await daemonApi.sessionOpen(
              {
                ...defaultLocalSessionParams(),
                cols: parsedCols,
                rows: parsedRows,
                encoding: encoding === "host" ? "utf-8" : encoding,
                output_buffer_bytes: Number(bufferBytes),
                ...(trimmedShell ? { shell: trimmedShell } : {}),
                ...(trimmedCwd ? { cwd: trimmedCwd } : {}),
              },
              { idempotency_key: newIdempotencyKey("gui-session-open") },
            )
          : await daemonApi.sessionOpen(
              {
                kind: "ssh",
                host_id: selectedHost?.id,
                cols: parsedCols,
                rows: parsedRows,
                term: "xterm-256color",
                encoding: encoding === "host" ? null : encoding,
                output_buffer_bytes: Number(bufferBytes),
              },
              { idempotency_key: newIdempotencyKey("gui-session-open") },
            );
      onOpened(session);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setStarting(false);
    }
  };

  return (
    <Modal
      title={t("sessions.openTitle")}
      subtitle={t("sessions.openDesc")}
      size="lg"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn secondary" onClick={onClose} disabled={starting}>
            {t("common.cancel")}
          </button>
          <button
            type="button"
            className="btn primary"
            onClick={() => void handleOpen()}
            disabled={starting || (targetKind === "ssh" && !selectedHost)}
          >
            {starting ? <span className="spinner small" /> : <SquareTerminal size={15} />}
            {starting ? t("sessions.starting") : t("sessions.start")}
          </button>
        </>
      }
    >
      <div className="session-list-modal">
        {error ? <InlineError message={error} /> : null}
        <div className="segmented" role="tablist" aria-label={t("sessions.targetType")}>
          <button
            type="button"
            role="tab"
            aria-selected={targetKind === "ssh"}
            className={`segment${targetKind === "ssh" ? " active" : ""}`}
            onClick={() => switchTarget("ssh")}
          >
            <Server size={12} /> {t("sessions.targetSsh")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={targetKind === "local"}
            className={`segment${targetKind === "local" ? " active" : ""}`}
            onClick={() => switchTarget("local")}
          >
            <SquareTerminal size={12} /> {t("sessions.targetLocal")}
          </button>
        </div>

        {targetKind === "ssh" ? (
          hosts.length === 0 ? (
            <div className="inline-info">
              <span>{t("sessions.noHostsHint")}</span>
              <button type="button" className="btn sm ghost" onClick={onManageHosts}>
                {t("hosts.newHost")}
              </button>
            </div>
          ) : (
            <>
              <div className="search-box">
                <Search size={14} />
                <input
                  className="input"
                  value={search}
                  onChange={(event) => setSearch(event.target.value)}
                  placeholder={t("sessions.hostSearch")}
                  autoFocus
                />
              </div>
              <div className="host-pick-list">
                {filtered.map((host) => (
                  <button
                    key={host.id}
                    type="button"
                    className={`host-pick-row${selectedHostId === host.id ? " selected" : ""}`}
                    onClick={() => setSelectedHostId(host.id)}
                  >
                    <span className="host-avatar" style={{ width: 28, height: 28 }}>
                      <Server size={14} />
                    </span>
                    <span className="host-pick-main">
                      <span className="host-pick-name">{host.name}</span>
                      <span className="host-pick-addr" style={{ display: "block" }}>
                        {host.username}@{host.hostname}:{host.port}
                      </span>
                    </span>
                    {host.group ? (
                      <span className="mini-tag">{host.group.name}</span>
                    ) : null}
                    {host.credential_ref ? (
                      <StatusBadge tone="teal">{t("hosts.credential")}</StatusBadge>
                    ) : (
                      <StatusBadge tone="neutral">ssh-agent</StatusBadge>
                    )}
                  </button>
                ))}
                {filtered.length === 0 ? (
                  <div className="muted" style={{ padding: 12, fontSize: 12 }}>
                    {t("common.noData")}
                  </div>
                ) : null}
              </div>
              {selectedHost ? (
                <div className="inline-info">
                  {selectedHost.name} · {selectedHost.hostname}:{selectedHost.port} ·{" "}
                  {selectedHost.encoding} ·{" "}
                  {selectedHost.jump_host_ids && selectedHost.jump_host_ids.length > 0
                    ? t("hosts.jumpCount", {
                        count: selectedHost.jump_host_ids.length,
                      })
                    : selectedHost.proxy_url
                      ? t("hosts.proxy")
                      : t("hosts.direct")}
                </div>
              ) : null}
            </>
          )
        ) : (
          <>
            <div className="inline-info">{t("sessions.localPermissionNote")}</div>
            <div className="form-grid three">
              <Field label={t("sessions.localShell")} className="span-2">
                <input
                  className="input mono"
                  value={shell}
                  onChange={(event) => setShell(event.target.value)}
                  placeholder={t("sessions.localShellPlaceholder")}
                  autoFocus
                />
              </Field>
              <Field label={t("sessions.localCwd")}>
                <input
                  className="input mono"
                  value={cwd}
                  onChange={(event) => setCwd(event.target.value)}
                  placeholder={t("sessions.localCwdPlaceholder")}
                />
              </Field>
            </div>
          </>
        )}

        <div className="form-grid three">
          <Field label={t("sessions.encoding")}>
            <select
              className="select"
              value={encoding}
              onChange={(event) => setEncoding(event.target.value)}
            >
              {targetKind === "ssh" ? (
                <option value="host">
                  {t("sessions.followHost")}
                  {selectedHost ? ` (${selectedHost.encoding})` : ""}
                </option>
              ) : null}
              {ENCODINGS.map((item) => (
                <option key={item} value={item}>
                  {item}
                </option>
              ))}
            </select>
          </Field>
          <Field label={t("sessions.cols")}>
            <input
              className="input"
              type="number"
              min={1}
              max={1000}
              value={cols}
              onChange={(event) => setCols(event.target.value)}
            />
          </Field>
          <Field label={t("sessions.rows")}>
            <input
              className="input"
              type="number"
              min={1}
              max={1000}
              value={rows}
              onChange={(event) => setRows(event.target.value)}
            />
          </Field>
          <Field label={t("sessions.outputBuffer")} className="span-2">
            <select
              className="select"
              value={bufferBytes}
              onChange={(event) => setBufferBytes(event.target.value)}
            >
              {BUFFER_OPTIONS.map((option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
          </Field>
          <Field label={t("sessions.term")}>
            <input className="input mono" value="xterm-256color" readOnly />
          </Field>
        </div>
      </div>
    </Modal>
  );
}
