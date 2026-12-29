import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Plus,
  RefreshCw,
  SquareTerminal,
  X,
} from "lucide-react";
import { errorMessage } from "../../api/client";
import { daemonApi } from "../../api/daemon";
import type { Session } from "../../api/types";
import {
  ConfirmDialog,
  CopyButton,
  EmptyState,
  StatusBadge,
  statusTone,
} from "../../components/ui";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import { useTheme } from "../../state/theme";
import { newIdempotencyKey } from "../../utils/ids";
import {
  isLocalSession,
  sessionTargetLabel,
} from "../../utils/sessionTarget";
import { OpenSessionDialog } from "./OpenSessionDialog";
import { TerminalView } from "./TerminalView";

function sessionDotClass(status: Session["status"]): string {
  if (status === "connected") return "online";
  if (
    status === "connecting" ||
    status === "authenticating" ||
    status === "reconnecting"
  ) {
    return "pending";
  }
  return "offline";
}

export function SessionsPage({
  active,
  embedded = false,
}: {
  active: boolean;
  embedded?: boolean;
}) {
  const { t } = useI18n();
  const { resolved: theme } = useTheme();
  const {
    sessions,
    sessionsBootstrapping,
    activeSessionId,
    selectSession,
    hosts,
    bridgeStatus,
    intent,
    clearIntent,
    refreshSessions,
    upsertSession,
    removeSession,
    showToast,
    navigate,
  } = useAppStore();

  const [openDialog, setOpenDialog] = useState(false);
  const [closeTarget, setCloseTarget] = useState<Session | null>(null);
  const [closing, setClosing] = useState(false);
  const [closeError, setCloseError] = useState<string | null>(null);

  useEffect(() => {
    if (!bridgeStatus.daemon_connected) return;
    void refreshSessions().catch(() => {});
  }, [bridgeStatus.daemon_connected, refreshSessions]);

  useEffect(() => {
    if (active && bridgeStatus.daemon_connected) {
      void refreshSessions().catch(() => {});
    }
  }, [active, bridgeStatus.daemon_connected, refreshSessions]);

  useEffect(() => {
    if (sessions.length === 0) {
      if (activeSessionId !== null) selectSession(null);
      return;
    }
    if (
      activeSessionId &&
      sessions.some((session) => session.id === activeSessionId)
    ) {
      return;
    }
    const preferred =
      sessions.find((session) => session.status === "connected") ??
      sessions[0];
    selectSession(preferred.id);
  }, [activeSessionId, selectSession, sessions]);

  useEffect(() => {
    if (active && intent === "open-session") {
      clearIntent();
      setOpenDialog(true);
    }
  }, [active, clearIntent, intent]);

  const activeSession = useMemo(
    () =>
      sessions.find((session) => session.id === activeSessionId) ??
      sessions[0] ??
      null,
    [activeSessionId, sessions],
  );

  const handleResize = useCallback(
    async (id: string, cols: number, rows: number) => {
      try {
        const updated = await daemonApi.sessionResize(id, cols, rows, {
          idempotency_key: newIdempotencyKey("gui-session-resize"),
        });
        upsertSession(updated);
      } catch {
        // Reconnect windows reject resize; the terminal refits again once the
        // session returns to connected.
      }
    },
    [upsertSession],
  );

  const handleInputError = useCallback(
    (message: string) => {
      showToast({
        tone: "warning",
        title: t("sessions.status"),
        message,
      });
    },
    [showToast, t],
  );

  const handleCloseSession = async () => {
    if (!closeTarget) return;
    setClosing(true);
    setCloseError(null);
    try {
      await daemonApi.sessionClose(closeTarget.id, {
        idempotency_key: newIdempotencyKey("gui-session-close"),
      });
      removeSession(closeTarget.id);
      if (activeSessionId === closeTarget.id) {
        selectSession(null);
      }
      setCloseTarget(null);
      showToast({ tone: "success", title: t("sessions.closed") });
    } catch (error) {
      setCloseError(errorMessage(error));
    } finally {
      setClosing(false);
    }
  };

  const sessionInfo = activeSession
    ? [
        activeSession.id,
        sessionTargetLabel(activeSession),
        `status=${activeSession.status}`,
        `encoding=${activeSession.encoding}`,
        `size=${activeSession.cols}x${activeSession.rows}`,
      ].join("\n")
    : "";

  const activeBanner =
    activeSession?.status === "reconnecting" ? (
      <div className="terminal-status-banner warning">
        <RefreshCw size={14} className="spin-icon" />
        <span>
          {t("sessions.reconnectingHint")}
          {activeSession.last_error ? ` · ${activeSession.last_error}` : ""}
        </span>
      </div>
    ) : activeSession?.status === "failed" ? (
      <div className="terminal-status-banner error">
        <span>
          {t("sessions.failedHint")}
          {activeSession.last_error ? ` · ${activeSession.last_error}` : ""}
        </span>
      </div>
    ) : activeSession?.status === "closed" ? (
      <div className="terminal-status-banner">
        <span>{t("sessions.closedHint")}</span>
      </div>
    ) : null;

  return (
    <div className={embedded ? "ssh-terminal-pane" : "page sessions-page"}>
      <div className="session-tabs-bar" role="tablist" aria-label={t("sessions.tabs")}>
        {sessions.map((session) => (
          <button
            key={session.id}
            type="button"
            role="tab"
            aria-selected={activeSession?.id === session.id}
            className={`session-tab${activeSession?.id === session.id ? " active" : ""}`}
            onClick={() => selectSession(session.id)}
            title={sessionTargetLabel(session)}
          >
            <span className={`bridge-dot ${sessionDotClass(session.status)}`} />
            <span className="session-tab-name">{session.title}</span>
            <span
              className="session-tab-close"
              role="button"
              tabIndex={0}
              title={t("sessions.close")}
              onClick={(event) => {
                event.stopPropagation();
                setCloseError(null);
                setCloseTarget(session);
              }}
              onKeyDown={(event) => {
                if (event.key === "Enter" || event.key === " ") {
                  event.preventDefault();
                  event.stopPropagation();
                  setCloseError(null);
                  setCloseTarget(session);
                }
              }}
            >
              <X size={12} />
            </span>
          </button>
        ))}
        <button
          type="button"
          className="icon-btn session-tab-plus"
          title={t("sessions.open")}
          onClick={() => setOpenDialog(true)}
        >
          <Plus size={16} />
        </button>
      </div>

      {activeSession ? (
        <>
          <div className="terminal-info-bar">
            <span className="info-item session-info-title">
              <SquareTerminal size={13} />
              <strong>{activeSession.title}</strong>
            </span>
            <span className="info-item mono session-info-target">
              {sessionTargetLabel(activeSession)}
            </span>
            {isLocalSession(activeSession) ? (
              <span className="mini-tag session-info-optional">
                {t("sessions.targetLocal")}
              </span>
            ) : null}
            <StatusBadge
              tone={statusTone(activeSession.status)}
              dot
              pulse={
                activeSession.status === "reconnecting" ||
                activeSession.status === "connecting"
              }
            >
              {t(
                `status.${activeSession.status}` as Parameters<typeof t>[0],
              )}
            </StatusBadge>
            <span className="info-item session-info-optional">
              {t("sessions.encodingLabel")}{" "}
              <strong>{activeSession.encoding}</strong>
            </span>
            <span className="info-item session-info-optional">
              {t("sessions.size")}{" "}
              <strong>
                {activeSession.cols}×{activeSession.rows}
              </strong>
            </span>
            {activeSession.reconnect_attempts > 0 ? (
              <span className="info-item session-info-optional">
                {t("sessions.reconnectAttempts")}{" "}
                <strong>{activeSession.reconnect_attempts}</strong>
              </span>
            ) : null}
            <span className="spacer" />
            <CopyButton
              className="icon-btn session-info-copy"
              text={sessionInfo}
              label={t("sessions.copyOutputInfo")}
              onCopied={() =>
                showToast({
                  tone: "success",
                  title: t("common.copiedToClipboard"),
                })
              }
            />
            <button
              type="button"
              className="btn sm ghost session-info-close"
              onClick={() => {
                setCloseError(null);
                setCloseTarget(activeSession);
              }}
            >
              <X size={13} />
              {t("sessions.close")}
            </button>
          </div>
          <div className="terminal-area">
            <div className="terminal-views">
              {sessions.map((session) => (
                <div
                  key={session.id}
                  className={`terminal-view${activeSession.id === session.id ? "" : " hidden"}`}
                >
                  <TerminalView
                    session={session}
                    active={activeSession.id === session.id}
                    theme={theme}
                    onError={handleInputError}
                    onResize={(id, cols, rows) =>
                      void handleResize(id, cols, rows)
                    }
                  />
                </div>
              ))}
            </div>
            {activeBanner}
          </div>
        </>
      ) : sessionsBootstrapping ? (
        <div
          className="session-empty-wrap"
          role="status"
          aria-label={t("sessions.openingLocal")}
        >
          <div className="session-opening-state">
            <span className="spinner" />
            <span>{t("sessions.openingLocal")}</span>
          </div>
        </div>
      ) : (
        <div className="session-empty-wrap">
          <EmptyState
            icon={<SquareTerminal size={26} />}
            title={t("sessions.emptyTitle")}
            description={t("sessions.emptyBody")}
            action={
              <button
                type="button"
                className="btn primary"
                onClick={() => setOpenDialog(true)}
              >
                <Plus size={15} />
                {t("sessions.open")}
              </button>
            }
          />
        </div>
      )}

      {openDialog ? (
        <OpenSessionDialog
          hosts={hosts}
          onClose={() => setOpenDialog(false)}
          onOpened={(session) => {
            upsertSession(session);
            selectSession(session.id);
            setOpenDialog(false);
            showToast({ tone: "success", title: t("sessions.opened") });
          }}
          onManageHosts={() => {
            setOpenDialog(false);
            navigate("hosts", "new-host");
          }}
        />
      ) : null}

      {closeTarget ? (
        <ConfirmDialog
          title={t("sessions.closeTitle")}
          message={
            <div>
              <div>{t("sessions.closeBody")}</div>
              <div
                className="mono muted text-caption mt-8 truncate"
                title={`${closeTarget.id} · ${sessionTargetLabel(closeTarget)}`}
              >
                {closeTarget.id} · {sessionTargetLabel(closeTarget)}
              </div>
            </div>
          }
          confirmLabel={t("sessions.closeConfirm")}
          cancelLabel={t("common.cancel")}
          busy={closing}
          error={closeError}
          onConfirm={() => void handleCloseSession()}
          onClose={() => {
            if (!closing) setCloseTarget(null);
          }}
        />
      ) : null}
    </div>
  );
}
