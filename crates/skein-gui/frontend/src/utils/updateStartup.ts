import type { UpdateCheckResponse } from "../api/updates";

export interface StartupUpdateConfig {
  enabled: boolean;
  check_on_startup: boolean;
}

export interface StartupUpdateApi {
  getConfig: () => Promise<StartupUpdateConfig>;
  check: () => Promise<UpdateCheckResponse>;
}

export interface StartupUpdateOutcome {
  ran: boolean;
  result: UpdateCheckResponse | null;
  error: unknown;
}

let startupCheck: Promise<StartupUpdateOutcome> | null = null;

async function performStartupUpdateCheck(
  api: StartupUpdateApi,
): Promise<StartupUpdateOutcome> {
  try {
    const config = await api.getConfig();
    if (!config.enabled || !config.check_on_startup) {
      return { ran: false, result: null, error: null };
    }
    return { ran: true, result: await api.check(), error: null };
  } catch (error) {
    return { ran: true, result: null, error };
  }
}

export function runStartupUpdateCheck(
  api: StartupUpdateApi,
): Promise<StartupUpdateOutcome> {
  if (!startupCheck) {
    startupCheck = performStartupUpdateCheck(api);
  }
  return startupCheck;
}

export function resetStartupUpdateGuardForTests(): void {
  startupCheck = null;
}
