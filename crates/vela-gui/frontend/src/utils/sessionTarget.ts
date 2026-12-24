import type { Session } from "../api/types";

export function isLocalSession(session: Pick<Session, "kind">): boolean {
  return session.kind === "local";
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
