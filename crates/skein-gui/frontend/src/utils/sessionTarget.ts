import type { Session, SessionOpenParams } from "../api/types";

export const DEFAULT_LOCAL_SESSION = {
  cols: 120,
  rows: 32,
  term: "xterm-256color",
  encoding: "utf-8",
  output_buffer_bytes: 262_144,
} as const;

export function defaultLocalSessionParams(): SessionOpenParams {
  return {
    kind: "local",
    ...DEFAULT_LOCAL_SESSION,
  };
}

export function isLocalSession(session: Pick<Session, "kind">): boolean {
  return session.kind === "local";
}

export function isLiveLocalSession(
  session: Pick<Session, "kind" | "status">,
): boolean {
  return (
    isLocalSession(session) &&
    session.status !== "closed" &&
    session.status !== "failed"
  );
}

export function sessionTargetLabel(
  session: Pick<
    Session,
    "kind" | "shell" | "username" | "hostname" | "port"
  >,
): string {
  if (isLocalSession(session)) {
    const shell = session.shell?.trim();
    return shell ? `local:${shell}` : "local";
  }
  return `${session.username}@${session.hostname}:${session.port}`;
}

export function localShellLabel(shell?: string | null): string {
  const trimmed = shell?.trim();
  return trimmed ? trimmed : "local";
}
