import { useEffect, useRef } from "react";
import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import { errorMessage } from "../../api/client";
import { daemonApi } from "../../api/daemon";
import type { Session } from "../../api/types";
import { useI18n } from "../../i18n";
import { sessionOutputHub } from "../../state/sessionOutputHub";
import { copyTextToClipboard } from "../../utils/clipboard";
import { SessionOutputTracker } from "../../utils/sessionOutput";
import { terminalTheme } from "../../utils/terminalTheme";

export function TerminalView({
  session,
  active,
  theme,
  onError,
  onResize,
}: {
  session: Session;
  active: boolean;
  theme: "light" | "dark";
  onError?: (message: string) => void;
  onResize?: (id: string, cols: number, rows: number) => void;
}) {
  const { t } = useI18n();
  const containerRef = useRef<HTMLDivElement | null>(null);
  const terminalRef = useRef<Terminal | null>(null);
  const fitRef = useRef<FitAddon | null>(null);
  const trackerRef = useRef<SessionOutputTracker | null>(null);
  const sessionRef = useRef(session);
  const themeRef = useRef(theme);
  const tRef = useRef(t);
  const onErrorRef = useRef(onError);
  const onResizeRef = useRef(onResize);
  const fitAndNotifyRef = useRef<() => void>(() => {});
  const previousStatusRef = useRef(session.status);

  sessionRef.current = session;
  themeRef.current = theme;
  tRef.current = t;
  onErrorRef.current = onError;
  onResizeRef.current = onResize;

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;

    const terminal = new Terminal({
      cursorBlink: true,
      cursorStyle: "block",
      fontFamily:
        '"JetBrains Mono", "Cascadia Code", "SFMono-Regular", Consolas, "Liberation Mono", monospace',
      fontSize: 13.5,
      lineHeight: 1.22,
      scrollback: 6000,
      convertEol: false,
      disableStdin: sessionRef.current.status !== "connected",
      theme: terminalTheme(themeRef.current),
      allowTransparency: false,
    });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    terminal.open(container);
    terminalRef.current = terminal;
    fitRef.current = fit;

    const sessionId = session.id;
    const tracker = new SessionOutputTracker({
      sessionId,
      write: (text) => terminal.write(text),
      read: (params) =>
        daemonApi.sessionRead({
          id: params.id,
          offset: params.offset ?? undefined,
          max_bytes: params.max_bytes,
        }),
      onError: (error) => {
        const status = sessionRef.current.status;
        if (status === "closed" || status === "failed") return;
        onErrorRef.current?.(errorMessage(error));
      },
    });
    trackerRef.current = tracker;
    tracker.markSeq(sessionRef.current.output_seq);

    const unsubscribeOutput = sessionOutputHub.subscribe(sessionId, (payload) => {
      tracker.onOutput(payload);
    });

    let inputBuffer = "";
    let inputTimer: number | undefined;
    let sendChain: Promise<void> = Promise.resolve();
    const flushInput = () => {
      if (inputTimer !== undefined) {
        window.clearTimeout(inputTimer);
        inputTimer = undefined;
      }
      const data = inputBuffer;
      inputBuffer = "";
      if (!data) return;
      sendChain = sendChain.then(async () => {
        try {
          await daemonApi.sessionSend(sessionId, data);
        } catch (error) {
          onErrorRef.current?.(errorMessage(error));
        }
      });
    };
    const handleInput = (data: string) => {
      if (sessionRef.current.status !== "connected") return;
      inputBuffer += data;
      if (/[\r\n\u0003\u0004]/.test(data)) {
        flushInput();
        return;
      }
      if (inputTimer !== undefined) window.clearTimeout(inputTimer);
      inputTimer = window.setTimeout(flushInput, 12);
    };

    const dataDisposable = terminal.onData(handleInput);
    terminal.attachCustomKeyEventHandler((event) => {
      if (event.type !== "keydown" || !event.ctrlKey || !event.shiftKey) {
        return true;
      }
      if (event.code === "KeyC") {
        const selection = terminal.getSelection();
        if (selection) void copyTextToClipboard(selection);
        return false;
      }
      if (event.code === "KeyV") {
        if (navigator.clipboard?.readText) {
          void navigator.clipboard
            .readText()
            .then((text) => {
              if (text) handleInput(text);
            })
            .catch(() => {});
        }
        return false;
      }
      return true;
    });

    let lastCols = terminal.cols;
    let lastRows = terminal.rows;
    const fitAndNotify = () => {
      if (
        !containerRef.current ||
        containerRef.current.clientWidth === 0 ||
        containerRef.current.clientHeight === 0
      ) {
        return;
      }
      try {
        fit.fit();
      } catch {
        return;
      }
      const cols = terminal.cols;
      const rows = terminal.rows;
      if (
        cols >= 1 &&
        rows >= 1 &&
        (cols !== lastCols || rows !== lastRows)
      ) {
        lastCols = cols;
        lastRows = rows;
        if (sessionRef.current.status === "connected") {
          onResizeRef.current?.(sessionId, cols, rows);
        }
      }
    };
    fitAndNotifyRef.current = fitAndNotify;

    let resizeTimer: number | undefined;
    const resizeObserver = new ResizeObserver(() => {
      if (resizeTimer !== undefined) window.clearTimeout(resizeTimer);
      resizeTimer = window.setTimeout(fitAndNotify, 90);
    });
    resizeObserver.observe(container);

    const raf = window.requestAnimationFrame(() => {
      fitAndNotify();
      void tracker.recover();
      if (active) terminal.focus();
    });

    return () => {
      window.cancelAnimationFrame(raf);
      if (resizeTimer !== undefined) window.clearTimeout(resizeTimer);
      if (inputTimer !== undefined) window.clearTimeout(inputTimer);
      dataDisposable.dispose();
      unsubscribeOutput();
      resizeObserver.disconnect();
      tracker.dispose();
      terminal.dispose();
      terminalRef.current = null;
      fitRef.current = null;
      trackerRef.current = null;
    };
    // Terminal lifetime is bound to the session id; dynamic session state is
    // read through refs so the terminal is never recreated on status changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [session.id]);

  useEffect(() => {
    const terminal = terminalRef.current;
    if (terminal) {
      terminal.options.theme = terminalTheme(theme);
    }
  }, [theme]);

  useEffect(() => {
    const terminal = terminalRef.current;
    if (!terminal) return;
    terminal.options.disableStdin = session.status !== "connected";
    if (
      previousStatusRef.current !== "connected" &&
      session.status === "connected"
    ) {
      void trackerRef.current?.recover();
    }
    previousStatusRef.current = session.status;
  }, [session.status]);

  useEffect(() => {
    if (!active) return;
    const raf = window.requestAnimationFrame(() => {
      fitAndNotifyRef.current();
      const terminal = terminalRef.current;
      if (terminal) terminal.focus();
    });
    return () => window.cancelAnimationFrame(raf);
  }, [active]);

  return (
    <div
      ref={containerRef}
      className="terminal-host"
      aria-label={`${t("sessions.tabs")} ${session.title}`}
    />
  );
}
