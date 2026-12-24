import {
  useEffect,
  useId,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { Check, Copy, X } from "lucide-react";
import { useI18n } from "../i18n";
import { copyTextToClipboard } from "../utils/clipboard";
import { formatJson } from "../utils/format";

export type BadgeTone =
  | "neutral"
  | "success"
  | "warning"
  | "danger"
  | "info"
  | "teal"
  | "violet";

export function StatusBadge({
  tone = "neutral",
  children,
  dot = false,
  pulse = false,
  title,
}: {
  tone?: BadgeTone;
  children: ReactNode;
  dot?: boolean;
  pulse?: boolean;
  title?: string;
}) {
  return (
    <span className={`badge badge-${tone}`} title={title}>
      {dot ? <span className={`badge-dot${pulse ? " pulse" : ""}`} /> : null}
      {children}
    </span>
  );
}

export function statusTone(status: string): BadgeTone {
  switch (status) {
    case "connected":
    case "online":
    case "succeeded":
    case "ok":
    case "success":
    case "available":
    case "active":
    case "direct":
      return "success";
    case "running":
    case "connecting":
    case "authenticating":
    case "reconnecting":
    case "queued":
    case "replayed":
    case "starting":
    case "degraded":
      return "warning";
    case "relayed":
      return "info";
    case "failed":
    case "unreachable":
    case "offline":
    case "interrupted":
    case "failure":
    case "error":
      return "danger";
    case "cancelled":
    case "closed":
    case "dry_run":
    case "stopped":
    case "disconnected":
      return "neutral";
    case "created":
      return "info";
    default:
      return "neutral";
  }
}

export function operationTone(status: string): BadgeTone {
  if (status === "running" || status === "queued") return "info";
  return statusTone(status);
}

export function Modal({
  title,
  subtitle,
  size = "md",
  onClose,
  children,
  footer,
  bodyClassName,
}: {
  title: ReactNode;
  subtitle?: ReactNode;
  size?: "sm" | "md" | "lg" | "xl";
  onClose: () => void;
  children: ReactNode;
  footer?: ReactNode;
  bodyClassName?: string;
}) {
  const titleId = useId();
  const modalRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      document.body.style.overflow = previousOverflow;
    };
  }, [onClose]);

  useEffect(() => {
    modalRef.current?.focus();
  }, []);

  return (
    <div
      className="modal-backdrop"
      role="presentation"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        ref={modalRef}
        className={`modal modal-${size}`}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
      >
        <div className="modal-header">
          <div className="modal-heading">
            <h2 id={titleId}>{title}</h2>
            {subtitle ? <p className="modal-subtitle">{subtitle}</p> : null}
          </div>
          <button
            type="button"
            className="icon-btn"
            onClick={onClose}
            aria-label="close"
          >
            <X size={18} />
          </button>
        </div>
        <div className={`modal-body${bodyClassName ? ` ${bodyClassName}` : ""}`}>
          {children}
        </div>
        {footer ? <div className="modal-footer">{footer}</div> : null}
      </div>
    </div>
  );
}

export function ConfirmDialog({
  title,
  message,
  confirmLabel,
  cancelLabel,
  tone = "danger",
  busy = false,
  error,
  onConfirm,
  onClose,
}: {
  title: ReactNode;
  message: ReactNode;
  confirmLabel: string;
  cancelLabel: string;
  tone?: "danger" | "primary";
  busy?: boolean;
  error?: ReactNode;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Modal
      title={title}
      size="sm"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn secondary" onClick={onClose} disabled={busy}>
            {cancelLabel}
          </button>
          <button
            type="button"
            className={`btn ${tone === "danger" ? "danger" : "primary"}`}
            onClick={onConfirm}
            disabled={busy}
          >
            {busy ? <span className="spinner small" /> : null}
            {confirmLabel}
          </button>
        </>
      }
    >
      <div className="confirm-body">{message}</div>
      {error ? <div className="inline-error">{error}</div> : null}
    </Modal>
  );
}

export function Field({
  label,
  hint,
  error,
  required,
  children,
  className,
}: {
  label: ReactNode;
  hint?: ReactNode;
  error?: ReactNode;
  required?: boolean;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div className={`field${className ? ` ${className}` : ""}`}>
      <div className="field-label-row">
        <span className="field-label">
          {label}
          {required ? <span className="required-mark">*</span> : null}
        </span>
      </div>
      {children}
      {error ? <div className="field-error">{error}</div> : null}
      {hint && !error ? <div className="field-hint">{hint}</div> : null}
    </div>
  );
}

export function EmptyState({
  icon,
  title,
  description,
  action,
  compact = false,
}: {
  icon?: ReactNode;
  title: string;
  description?: string;
  action?: ReactNode;
  compact?: boolean;
}) {
  return (
    <div className={`empty-state${compact ? " compact" : ""}`}>
      {icon ? <div className="empty-icon">{icon}</div> : null}
      <h3>{title}</h3>
      {description ? <p>{description}</p> : null}
      {action ? <div className="empty-action">{action}</div> : null}
    </div>
  );
}

export function ProgressBar({
  value,
  tone = "teal",
  animated = false,
}: {
  value: number;
  tone?: "teal" | "blue" | "amber" | "danger";
  animated?: boolean;
}) {
  const clamped = Math.min(1, Math.max(0, Number.isFinite(value) ? value : 0));
  return (
    <div className="progress-track" role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(clamped * 100)}>
      <div
        className={`progress-fill tone-${tone}${animated ? " animated" : ""}`}
        style={{ width: `${clamped * 100}%` }}
      />
    </div>
  );
}

export function JsonBlock({
  value,
  maxHeight = 280,
}: {
  value: unknown;
  maxHeight?: number;
}) {
  return (
    <pre className="code-block" style={{ maxHeight }}>
      <code>{formatJson(value)}</code>
    </pre>
  );
}

export function Tabs({
  items,
  active,
  onChange,
  className,
}: {
  items: Array<{ id: string; label: string; count?: number }>;
  active: string;
  onChange: (id: string) => void;
  className?: string;
}) {
  return (
    <div className={`tabs${className ? ` ${className}` : ""}`} role="tablist">
      {items.map((item) => (
        <button
          key={item.id}
          type="button"
          role="tab"
          aria-selected={active === item.id}
          className={`tab${active === item.id ? " active" : ""}`}
          onClick={() => onChange(item.id)}
        >
          {item.label}
          {item.count !== undefined ? <span className="tab-count">{item.count}</span> : null}
        </button>
      ))}
    </div>
  );
}

export function CopyButton({
  text,
  label,
  compact = true,
  showLabel = false,
  onCopied,
  onFailed,
  className,
}: {
  text: string;
  label?: string;
  compact?: boolean;
  showLabel?: boolean;
  onCopied?: () => void;
  onFailed?: () => void;
  className?: string;
}) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);
  const handleCopy = async () => {
    const ok = await copyTextToClipboard(text);
    if (ok) {
      setCopied(true);
      onCopied?.();
      window.setTimeout(() => setCopied(false), 1_500);
    } else {
      onFailed?.();
    }
  };
  return (
    <button
      type="button"
      className={
        className ??
        (compact
          ? `icon-btn${showLabel ? " with-label" : ""}`
          : `btn secondary${showLabel ? "" : " icon-only"}`)
      }
      onClick={handleCopy}
      title={label ?? t("common.copy")}
    >
      {copied ? <Check size={15} /> : <Copy size={15} />}
      {showLabel ? <span>{copied ? t("common.copied") : label ?? t("common.copy")}</span> : null}
    </button>
  );
}

export function InlineError({
  title,
  message,
  onRetry,
}: {
  title?: string;
  message: ReactNode;
  onRetry?: () => void;
}) {
  const { t } = useI18n();
  return (
    <div className="inline-error" role="alert">
      <div>
        {title ? <strong>{title}</strong> : null}
        <span>{message}</span>
      </div>
      {onRetry ? (
        <button type="button" className="btn sm secondary" onClick={onRetry}>
          {t("common.retry")}
        </button>
      ) : null}
    </div>
  );
}

export function FormSection({
  title,
  description,
  children,
  right,
}: {
  title: ReactNode;
  description?: ReactNode;
  children: ReactNode;
  right?: ReactNode;
}) {
  return (
    <section className="form-section">
      <div className="form-section-head">
        <div>
          <h3>{title}</h3>
          {description ? <p>{description}</p> : null}
        </div>
        {right}
      </div>
      <div className="form-section-body">{children}</div>
    </section>
  );
}

export function Spinner({ label }: { label?: string }) {
  return (
    <span className="spinner-wrap">
      <span className="spinner" />
      {label ? <span>{label}</span> : null}
    </span>
  );
}

export function useAutoId(prefix: string): string {
  const id = useId();
  return `${prefix}-${id}`;
}
