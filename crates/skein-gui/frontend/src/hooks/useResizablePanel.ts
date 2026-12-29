import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
} from "react";

const KEYBOARD_STEP = 16;
const KEYBOARD_LARGE_STEP = 48;
const RESIZE_BODY_CLASS = "panel-resizing";

export function clampPanelSize(value: number, min: number, max: number): number {
  if (max < min) return max;
  return Math.min(max, Math.max(min, value));
}

export function readStoredPanelSize(storageKey: string): number | null {
  try {
    const raw = window.localStorage.getItem(storageKey);
    if (!raw) return null;
    const parsed = Number(raw);
    return Number.isFinite(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

export function writeStoredPanelSize(storageKey: string, value: number): void {
  try {
    window.localStorage.setItem(storageKey, String(Math.round(value)));
  } catch {
    // Storage may be disabled in hardened webviews; resizing still works in memory.
  }
}

export function clearStoredPanelSize(storageKey: string): void {
  try {
    window.localStorage.removeItem(storageKey);
  } catch {
    // Ignore storage failures so double-click reset always restores the default.
  }
}

export interface ResizablePanelOptions {
  storageKey: string;
  defaultValue: number;
  min: number;
  max: number;
  orientation: "vertical" | "horizontal";
  /** +1 grows with increasing client coordinate; -1 grows when dragging toward the start. */
  direction: 1 | -1;
}

export interface ResizableHandleAttributes<T extends HTMLElement> {
  role: "separator";
  tabIndex: 0;
  "aria-orientation": "vertical" | "horizontal";
  "aria-valuemin": number;
  "aria-valuemax": number;
  "aria-valuenow": number;
  onPointerDown: (event: ReactPointerEvent<T>) => void;
  onPointerMove: (event: ReactPointerEvent<T>) => void;
  onPointerUp: (event: ReactPointerEvent<T>) => void;
  onPointerCancel: (event: ReactPointerEvent<T>) => void;
  onLostPointerCapture: (event: ReactPointerEvent<T>) => void;
  onKeyDown: (event: ReactKeyboardEvent<T>) => void;
  onDoubleClick: (event: ReactMouseEvent<T>) => void;
}

export function useResizablePanel<T extends HTMLElement = HTMLElement>({
  storageKey,
  defaultValue,
  min,
  max,
  orientation,
  direction,
}: ResizablePanelOptions) {
  const safeMin = Math.max(0, Math.min(min, max));
  const safeMax = Math.max(safeMin, max);
  const [storedSize, setStoredSize] = useState<number | null>(() =>
    readStoredPanelSize(storageKey),
  );
  const [dragging, setDragging] = useState(false);
  const dragRef = useRef<{
    pointerId: number | undefined;
    startCoordinate: number;
    startSize: number;
  } | null>(null);
  const effectiveSize = Math.round(
    clampPanelSize(storedSize ?? defaultValue, safeMin, safeMax),
  );
  const effectiveRef = useRef(effectiveSize);
  effectiveRef.current = effectiveSize;
  const boundsRef = useRef({ min: safeMin, max: safeMax });
  boundsRef.current = { min: safeMin, max: safeMax };

  useEffect(
    () => () => {
      dragRef.current = null;
      document.body.classList.remove(RESIZE_BODY_CLASS);
    },
    [],
  );

  const commit = useCallback(
    (nextSize: number) => {
      const clamped = Math.round(
        clampPanelSize(nextSize, boundsRef.current.min, boundsRef.current.max),
      );
      setStoredSize(clamped);
      writeStoredPanelSize(storageKey, clamped);
      return clamped;
    },
    [storageKey],
  );

  const reset = useCallback(() => {
    clearStoredPanelSize(storageKey);
    setStoredSize(null);
    dragRef.current = null;
    document.body.classList.remove(RESIZE_BODY_CLASS);
  }, [storageKey]);

  const onPointerDown = useCallback(
    (event: ReactPointerEvent<T>) => {
      if (event.pointerType === "mouse" && event.button !== 0) return;
      event.currentTarget.focus({ preventScroll: true });
      dragRef.current = {
        pointerId: event.pointerId,
        startCoordinate:
          orientation === "vertical" ? event.clientX : event.clientY,
        startSize: effectiveRef.current,
      };
      try {
        event.currentTarget.setPointerCapture(event.pointerId);
      } catch {
        // jsdom and older engines may lack pointer capture; element handlers still work.
      }
      // Add the class synchronously so text selection is blocked before the first move.
      document.body.classList.add(RESIZE_BODY_CLASS);
      setDragging(true);
    },
    [orientation],
  );

  const onPointerMove = useCallback(
    (event: ReactPointerEvent<T>) => {
      const drag = dragRef.current;
      if (!drag) return;
      if (
        drag.pointerId !== undefined &&
        event.pointerId !== undefined &&
        drag.pointerId !== event.pointerId
      ) {
        return;
      }
      const coordinate =
        orientation === "vertical" ? event.clientX : event.clientY;
      const delta = (coordinate - drag.startCoordinate) * direction;
      commit(drag.startSize + delta);
    },
    [commit, direction, orientation],
  );

  const finishDrag = useCallback((event: ReactPointerEvent<T>) => {
    const drag = dragRef.current;
    if (!drag) return;
    if (
      drag.pointerId !== undefined &&
      event.pointerId !== undefined &&
      drag.pointerId !== event.pointerId
    ) {
      return;
    }
    dragRef.current = null;
    try {
      if (
        drag.pointerId !== undefined &&
        event.currentTarget.hasPointerCapture?.(drag.pointerId)
      ) {
        event.currentTarget.releasePointerCapture(drag.pointerId);
      }
    } catch {
      // Ignore capture cleanup failures after a cancelled pointer.
    }
    document.body.classList.remove(RESIZE_BODY_CLASS);
    setDragging(false);
  }, []);

  const onKeyDown = useCallback(
    (event: ReactKeyboardEvent<T>) => {
      const step = event.shiftKey ? KEYBOARD_LARGE_STEP : KEYBOARD_STEP;
      let nextSize = effectiveRef.current;
      if (orientation === "vertical") {
        if (event.key === "ArrowLeft") nextSize -= step;
        else if (event.key === "ArrowRight") nextSize += step;
        else if (event.key === "Home") nextSize = boundsRef.current.min;
        else if (event.key === "End") nextSize = boundsRef.current.max;
        else return;
      } else if (event.key === "ArrowUp") nextSize += step;
      else if (event.key === "ArrowDown") nextSize -= step;
      else if (event.key === "Home") nextSize = boundsRef.current.min;
      else if (event.key === "End") nextSize = boundsRef.current.max;
      else return;
      event.preventDefault();
      commit(nextSize);
    },
    [commit, orientation],
  );

  const onDoubleClick = useCallback(
    (event: ReactMouseEvent<T>) => {
      event.preventDefault();
      reset();
    },
    [reset],
  );

  const handleProps: ResizableHandleAttributes<T> = {
    role: "separator",
    tabIndex: 0,
    "aria-orientation": orientation,
    "aria-valuemin": Math.round(safeMin),
    "aria-valuemax": Math.round(safeMax),
    "aria-valuenow": effectiveSize,
    onPointerDown,
    onPointerMove,
    onPointerUp: finishDrag,
    onPointerCancel: finishDrag,
    onLostPointerCapture: finishDrag,
    onKeyDown,
    onDoubleClick,
  };

  return {
    size: effectiveSize,
    min: safeMin,
    max: safeMax,
    dragging,
    handleProps,
    reset,
  };
}
