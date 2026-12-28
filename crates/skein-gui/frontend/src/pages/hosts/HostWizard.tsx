import { useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  ArrowRight,
  Check,
  Eye,
  EyeOff,
  KeyRound,
  RefreshCw,
  ShieldCheck,
  Upload,
} from "lucide-react";
import { errorMessage, normalizeSkeinError } from "../../api/client";
import { daemonApi } from "../../api/daemon";
import type {
  CredentialMetadata,
  Group,
  Host,
  Operation,
} from "../../api/types";
import {
  Field,
  FormSection,
  InlineError,
  Modal,
  ProgressBar,
  StatusBadge,
  operationTone,
} from "../../components/ui";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import { formatDuration, shortId } from "../../utils/format";
import {
  ENCODINGS,
  HOST_KEY_POLICIES,
  buildHostCreate,
  buildHostPatch,
  emptyHostForm,
  parseTags,
  type HostFormState,
} from "../../utils/hostForm";
import {
  WIZARD_STEPS,
  buildCredentialSecret,
  formatSshTarget,
  loginCredentials,
  parseSshTarget,
  validateWizardAddressStep,
  validateWizardStep,
  type WizardAuthMode,
  type WizardAuthState,
  type WizardStep,
} from "../../utils/hostWizard";
import { newIdempotencyKey } from "../../utils/ids";

const AUTH_MODES: Array<{ id: WizardAuthMode; key: string }> = [
  { id: "none", key: "hostWizard.authNone" },
  { id: "existing", key: "hostWizard.authExisting" },
  { id: "password", key: "hostWizard.authPassword" },
  { id: "privateKey", key: "hostWizard.authPrivateKey" },
];

const ADDRESS_FIELDS = new Set(["name", "hostname", "port", "username"]);
const AUTH_FIELDS = new Set([
  "existingCredentialId",
  "password",
  "privateKey",
  "label",
]);

export function HostWizard({
  groups,
  credentials,
  allHosts,
  onClose,
  onSaved,
}: {
  groups: Group[];
  credentials: CredentialMetadata[];
  allHosts: Host[];
  onClose: () => void;
  onSaved: (host: Host) => void;
}) {
  const { t, tDynamic } = useI18n();
  const {
    operations,
    upsertHost,
    upsertOperation,
    waitForOperation,
    refreshCredentials,
    openHostSession,
    showToast,
  } = useAppStore();

  const [step, setStep] = useState<WizardStep>("address");
  const [form, setForm] = useState<HostFormState>(emptyHostForm);
  const [targetText, setTargetText] = useState("");
  const [targetTouched, setTargetTouched] = useState(false);
  const [nameTouched, setNameTouched] = useState(false);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [auth, setAuth] = useState<WizardAuthState>(() => ({
    mode: "none",
    existingCredentialId: "",
    password: "",
    privateKey: "",
    passphrase: "",
    label: "",
  }));
  const [showSecret, setShowSecret] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [serverError, setServerError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [opening, setOpening] = useState(false);
  const [openAfterSave, setOpenAfterSave] = useState(true);
  const [testOperation, setTestOperation] = useState<Operation | null>(null);
  const [testError, setTestError] = useState<string | null>(null);
  const [importedCredentialLabel, setImportedCredentialLabel] = useState("");

  const savedHostRef = useRef<Host | null>(null);
  const importedCredentialRef = useRef<string | null>(null);
  const importedKindRef = useRef<"ssh_password" | "ssh_private_key" | null>(
    null,
  );
  const importedVersionRef = useRef(0);
  const secretVersionRef = useRef(0);
  const lastSubmitRef = useRef<{ signature: string; key: string } | null>(null);

  const activeTestOperation = useMemo(() => {
    if (!testOperation) return null;
    return (
      operations.find((operation) => operation.id === testOperation.id) ??
      testOperation
    );
  }, [operations, testOperation]);

  const parsed = useMemo(() => parseSshTarget(targetText), [targetText]);
  const loginOptions = useMemo(() => loginCredentials(credentials), [credentials]);
  const proxyCredentials = useMemo(
    () => credentials.filter((item) => item.kind === "proxy_password"),
    [credentials],
  );
  const availableCredentialIds = useMemo(() => {
    const ids = loginOptions.map((item) => item.id);
    if (
      importedCredentialRef.current &&
      !ids.includes(importedCredentialRef.current)
    ) {
      ids.push(importedCredentialRef.current);
    }
    return ids;
  }, [importedCredentialLabel, loginOptions]);

  const busy = saving || testing || opening;
  const stepIndex = WIZARD_STEPS.indexOf(step);
  const suggestedLabel = (
    hostname: string,
    kind: "ssh_password" | "ssh_private_key",
  ) =>
    kind === "ssh_password"
      ? t("hostWizard.credentialLabelPlaceholder", {
          host: hostname.trim() || "SSH",
        })
      : t("hostWizard.keyLabelPlaceholder", {
          host: hostname.trim() || "SSH",
        });

  useEffect(() => {
    if (step !== "auth") return;
    setAuth((current) => {
      if (current.mode !== "password" && current.mode !== "privateKey") {
        return current;
      }
      if (current.label.trim()) return current;
      return {
        ...current,
        label: suggestedLabel(
          form.hostname,
          current.mode === "password" ? "ssh_password" : "ssh_private_key",
        ),
      };
    });
  }, [form.hostname, step, t]);

  const clearError = (field: string) => {
    setErrors((current) => {
      if (!current[field]) return current;
      const next = { ...current };
      delete next[field];
      return next;
    });
  };

  const errorText = (field: string) =>
    errors[field] ? tDynamic(errors[field], errors[field]) : undefined;

  const handleTargetChange = (value: string) => {
    setTargetText(value);
    setServerError(null);
    const nextParsed = parseSshTarget(value);
    if (!nextParsed.valid) return;
    setForm((current) => {
      const next = { ...current };
      if (nextParsed.hasUsername) next.username = nextParsed.username;
      next.hostname = nextParsed.hostname;
      if (nextParsed.hasPort) next.port = nextParsed.port;
      if (!nameTouched) next.name = nextParsed.hostname;
      return next;
    });
    clearError("hostname");
    clearError("username");
    clearError("port");
    if (!nameTouched) clearError("name");
  };

  const updateAddressField = (
    field: "username" | "hostname" | "port" | "name",
    value: string,
  ) => {
    const next: HostFormState = { ...form, [field]: value };
    if (field === "name") {
      setNameTouched(true);
    } else if (!nameTouched && field === "hostname") {
      next.name = value;
    }
    setForm(next);
    if (field !== "name") {
      setTargetText(formatSshTarget(next.username, next.hostname, next.port));
    }
    clearError(field);
  };

  const updateAdvanced = <K extends keyof HostFormState>(
    field: K,
    value: HostFormState[K],
  ) => {
    setForm((current) => ({ ...current, [field]: value }));
    clearError(field);
  };

  const toggleJump = (id: string) => {
    setForm((current) => ({
      ...current,
      jumpHostIds: current.jumpHostIds.includes(id)
        ? current.jumpHostIds.filter((item) => item !== id)
        : [...current.jumpHostIds, id],
    }));
    clearError("jumpHostIds");
  };

  const changeAuthMode = (mode: WizardAuthMode) => {
    setServerError(null);
    setErrors({});
    if (mode !== auth.mode) secretVersionRef.current += 1;
    setAuth((current) => {
      const passwordDefault = suggestedLabel(
        form.hostname,
        "ssh_password",
      );
      const keyDefault = suggestedLabel(
        form.hostname,
        "ssh_private_key",
      );
      const labelIsDefault =
        !current.label.trim() ||
        current.label === passwordDefault ||
        current.label === keyDefault;
      let label = current.label;
      if (mode === "password") {
        label = labelIsDefault ? passwordDefault : label;
      } else if (mode === "privateKey") {
        label = labelIsDefault ? keyDefault : label;
      }
      return { ...current, mode, label };
    });
  };

  const handleKeyFile = async (file: File | undefined) => {
    if (!file) return;
    try {
      const text = await file.text();
      secretVersionRef.current += 1;
      setAuth((current) => ({ ...current, privateKey: text }));
      clearError("privateKey");
      setServerError(null);
    } catch (error) {
      setServerError(errorMessage(error));
    }
  };

  const focusErrors = (validation: Record<string, string>) => {
    const keys = Object.keys(validation);
    if (keys.length === 0) return;
    if (keys.some((key) => ADDRESS_FIELDS.has(key) || !AUTH_FIELDS.has(key))) {
      if (keys.some((key) => !ADDRESS_FIELDS.has(key) && !AUTH_FIELDS.has(key))) {
        setAdvancedOpen(true);
      }
      setStep("address");
    } else if (keys.some((key) => AUTH_FIELDS.has(key))) {
      setStep("auth");
    }
    showToast({
      tone: "warning",
      title: t("validation.formSummary", { count: keys.length }),
    });
  };

  const validateConfirm = (): boolean => {
    const validation = validateWizardStep(
      "confirm",
      form,
      auth,
      availableCredentialIds,
    );
    setErrors(validation);
    if (Object.keys(validation).length > 0) {
      focusErrors(validation);
      return false;
    }
    return true;
  };

  const nextSubmitKey = (signature: string, prefix: string): string => {
    if (!lastSubmitRef.current || lastSubmitRef.current.signature !== signature) {
      lastSubmitRef.current = {
        signature,
        key: newIdempotencyKey(prefix),
      };
    }
    return lastSubmitRef.current.key;
  };

  const ensureSaved = async (): Promise<Host | null> => {
    if (saving) return null;
    setServerError(null);
    if (!validateConfirm()) return null;

    setSaving(true);
    const previousImportedId = importedCredentialRef.current;
    try {
      const nextForm: HostFormState = { ...form };
      if (auth.mode === "none") {
        nextForm.credentialRef = "";
      } else if (auth.mode === "existing") {
        nextForm.credentialRef = auth.existingCredentialId;
      } else {
        const kind =
          auth.mode === "password" ? "ssh_password" : "ssh_private_key";
        const secret =
          auth.mode === "password"
            ? auth.password
            : buildCredentialSecret(
                "privateKey",
                auth.privateKey,
                auth.passphrase,
              );
        let credentialId = importedCredentialRef.current;
        if (
          !credentialId ||
          importedKindRef.current !== kind ||
          importedVersionRef.current !== secretVersionRef.current
        ) {
          const created = await daemonApi.credentialImport({
            kind,
            label: auth.label.trim(),
            secret,
          });
          credentialId = created.id;
          importedCredentialRef.current = credentialId;
          importedKindRef.current = kind;
          importedVersionRef.current = secretVersionRef.current;
          setImportedCredentialLabel(created.label);
          void refreshCredentials().catch(() => {});
        }
        nextForm.credentialRef = credentialId;
      }

      const savedHost = savedHostRef.current;
      let saved: Host;
      if (savedHost) {
        const patch = buildHostPatch(savedHost, nextForm);
        if (Object.keys(patch).length === 0) {
          saved = savedHost;
        } else {
          const signature = JSON.stringify({
            mode: "update",
            id: savedHost.id,
            revision: savedHost.revision,
            patch,
          });
          const outcome = await daemonApi.hostUpdate(
            savedHost.id,
            savedHost.revision,
            patch,
            {
              idempotency_key: nextSubmitKey(signature, "gui-host-update"),
            },
          );
          saved = outcome.result;
        }
      } else {
        const payload = buildHostCreate(nextForm);
        const signature = JSON.stringify({ mode: "create", payload });
        const outcome = await daemonApi.hostCreate(payload, {
          idempotency_key: nextSubmitKey(signature, "gui-host-create"),
        });
        saved = outcome.result;
      }

      setForm(nextForm);
      savedHostRef.current = saved;
      upsertHost(saved);
      onSaved(saved);

      if (
        previousImportedId &&
        previousImportedId !== nextForm.credentialRef
      ) {
        importedCredentialRef.current = null;
        importedKindRef.current = null;
        importedVersionRef.current = 0;
        setImportedCredentialLabel("");
        void daemonApi
          .credentialDelete(previousImportedId, {
            idempotency_key: newIdempotencyKey("gui-credential-cleanup"),
          })
          .then(() => refreshCredentials())
          .catch(() => {});
      }

      if (auth.mode === "password" || auth.mode === "privateKey") {
        setAuth((current) => ({
          ...current,
          mode: "existing",
          existingCredentialId: nextForm.credentialRef,
          password: "",
          privateKey: "",
          passphrase: "",
        }));
      }
      return saved;
    } catch (error) {
      const normalized = normalizeSkeinError(error);
      let message = errorMessage(normalized);
      if (normalized.code === "validation_failed" && normalized.details) {
        message = `${message} · ${JSON.stringify(normalized.details)}`;
      }
      setServerError(message);
      return null;
    } finally {
      setSaving(false);
    }
  };

  const handleTest = async () => {
    if (busy) return;
    setTestError(null);
    setTesting(true);
    try {
      const saved = await ensureSaved();
      if (!saved) return;
      setTestOperation(null);
      const outcome = await daemonApi.hostTestConnection(saved.id, {
        idempotency_key: newIdempotencyKey("gui-host-test"),
      });
      upsertOperation(outcome.result);
      setTestOperation(outcome.result);
      const finished = await waitForOperation(outcome.result.id, 15_000);
      if (finished) setTestOperation(finished);
    } catch (error) {
      setTestError(errorMessage(error));
    } finally {
      setTesting(false);
    }
  };

  const handleFinish = async () => {
    if (busy) return;
    setOpening(true);
    try {
      const saved = await ensureSaved();
      if (!saved) return;
      if (!openAfterSave) {
        showToast({ tone: "success", title: t("common.success") });
        onClose();
        return;
      }
      const opened = await openHostSession(saved);
      if (opened) onClose();
    } finally {
      setOpening(false);
    }
  };

  const handleClose = () => {
    if (busy) return;
    onClose();
  };

  const handleNextFromAddress = () => {
    setTargetTouched(true);
    if (targetText.trim() && !parsed.valid) {
      showToast({ tone: "warning", title: t("hostWizard.parseError") });
      return;
    }
    const validation = validateWizardAddressStep(form);
    setErrors(validation);
    if (Object.keys(validation).length > 0) {
      showToast({
        tone: "warning",
        title: t("validation.formSummary", {
          count: Object.keys(validation).length,
        }),
      });
      return;
    }
    setStep("auth");
  };

  const handleNextFromAuth = () => {
    const validation = validateWizardStep(
      "confirm",
      form,
      auth,
      availableCredentialIds,
    );
    setErrors(validation);
    if (Object.keys(validation).length > 0) {
      focusErrors(validation);
      return;
    }
    setStep("confirm");
  };

  const testRunning =
    testing ||
    activeTestOperation?.status === "queued" ||
    activeTestOperation?.status === "running";
  const testResult =
    activeTestOperation?.result &&
    typeof activeTestOperation.result === "object" &&
    activeTestOperation.result !== null
      ? (activeTestOperation.result as Record<string, unknown>)
      : null;
  const testPassed =
    activeTestOperation?.status === "succeeded" &&
    testResult?.reachable !== false &&
    testResult?.authenticated !== false;
  const testFailed =
    activeTestOperation !== null &&
    !testRunning &&
    !testPassed;

  const targetError =
    targetTouched && targetText.trim() && !parsed.valid
      ? t("hostWizard.parseError")
      : errorText("hostname");
  const targetHint =
    parsed.valid && (parsed.hasUsername || parsed.hasPort)
      ? t("hostWizard.parsed")
      : undefined;

  const summaryAuth = useMemo(() => {
    if (auth.mode === "none") return t("hostWizard.authNone");
    if (auth.mode === "password") return t("hostWizard.authPassword");
    if (auth.mode === "privateKey") return t("hostWizard.authPrivateKey");
    const found = credentials.find(
      (item) => item.id === auth.existingCredentialId,
    );
    if (found) {
      return `${found.label} · ${t(
        `credKind.${found.kind}` as Parameters<typeof t>[0],
      )}`;
    }
    if (
      importedCredentialLabel &&
      auth.existingCredentialId === importedCredentialRef.current
    ) {
      return importedCredentialLabel;
    }
    return auth.existingCredentialId
      ? shortId(auth.existingCredentialId, 10)
      : t("hostWizard.authNone");
  }, [auth, credentials, importedCredentialLabel, t]);

  const summaryAdvanced = useMemo(() => {
    const parts: string[] = [];
    if (form.groupId) parts.push(t("hostForm.group"));
    if (parseTags(form.tagsText).length > 0) parts.push(t("hostForm.tags"));
    if (form.jumpHostIds.length > 0) parts.push(t("hostForm.jumpHosts"));
    if (form.proxyUrl.trim()) parts.push(t("hostForm.proxyUrl"));
    if (form.networkNodeId.trim()) parts.push(t("hostForm.networkNode"));
    if (form.encoding !== "utf-8") parts.push(t("hostForm.encoding"));
    if (
      form.connectTimeoutMs !== "10000" ||
      form.keepaliveIntervalS !== "30" ||
      form.keepaliveMaxMisses !== "3"
    ) {
      parts.push(t("hosts.keepalive"));
    }
    if (form.hostKeyPolicy !== "accept_new") parts.push(t("hostForm.hostKeyPolicy"));
    return parts.length > 0
      ? parts.join(" · ")
      : t("hostWizard.summaryAdvancedDefault");
  }, [form, t]);

  const footer = (
    <>
      <button
        type="button"
        className="btn ghost"
        onClick={handleClose}
        disabled={busy}
      >
        {t("common.cancel")}
      </button>
      {step !== "address" ? (
        <button
          type="button"
          className="btn secondary"
          onClick={() =>
            setStep(step === "confirm" ? "auth" : "address")
          }
          disabled={busy}
        >
          <ArrowLeft size={14} />
          {t("hostWizard.back")}
        </button>
      ) : null}
      {step === "address" ? (
        <button
          type="button"
          className="btn primary"
          onClick={handleNextFromAddress}
        >
          {t("hostWizard.next")}
          <ArrowRight size={14} />
        </button>
      ) : null}
      {step === "auth" ? (
        <>
          <button
            type="button"
            className="btn secondary"
            onClick={() => void handleTest()}
            disabled={busy || testRunning}
          >
            {saving || testing || testRunning ? (
              <RefreshCw size={14} className="spin-icon" />
            ) : (
              <ShieldCheck size={14} />
            )}
            {saving
              ? t("hostWizard.testSaving")
              : testing || testRunning
                ? t("hostWizard.testing")
                : t("hostWizard.testButton")}
          </button>
          <button
            type="button"
            className="btn primary"
            onClick={handleNextFromAuth}
            disabled={busy}
          >
            {t("hostWizard.next")}
            <ArrowRight size={14} />
          </button>
        </>
      ) : null}
      {step === "confirm" ? (
        <button
          type="button"
          className="btn primary"
          onClick={() => void handleFinish()}
          disabled={busy}
        >
          {saving || opening ? (
            <span className="spinner small" />
          ) : openAfterSave ? (
            <ArrowRight size={14} />
          ) : (
            <Check size={14} />
          )}
          {openAfterSave
            ? t("hostWizard.openTerminal")
            : t("hostWizard.saveOnly")}
        </button>
      ) : null}
    </>
  );

  return (
    <Modal
      title={t("hostWizard.title")}
      subtitle={t("hostWizard.subtitle")}
      size="lg"
      bodyClassName="host-wizard-body"
      onClose={handleClose}
      footer={footer}
    >
      <ol className="wizard-steps" aria-label={t("hostWizard.subtitle")}>
        {WIZARD_STEPS.map((item, index) => {
          const done = index < stepIndex;
          const current = index === stepIndex;
          const label =
            item === "address"
              ? t("hostWizard.stepAddress")
              : item === "auth"
                ? t("hostWizard.stepAuth")
                : t("hostWizard.stepConfirm");
          return (
            <li
              key={item}
              className={`wizard-step${current ? " active" : ""}${done ? " done" : ""}`}
            >
              <span className="wizard-step-index">
                {done ? <Check size={12} /> : index + 1}
              </span>
              <span>{label}</span>
            </li>
          );
        })}
      </ol>

      {serverError ? (
        <div className="editor-error">
          <InlineError title={t("hostForm.serverError")} message={serverError} />
        </div>
      ) : null}

      {step === "address" ? (
        <div className="form-tab-panel wizard-panel">
          <FormSection
            title={t("hostWizard.addressTitle")}
            description={t("hostWizard.addressDesc")}
          >
            <div className="form-grid">
              <Field
                label={t("hostWizard.targetLabel")}
                hint={targetHint}
                error={targetError}
                className="span-2"
              >
                <input
                  className={`input mono${targetError ? " invalid" : ""}`}
                  value={targetText}
                  onChange={(event) => handleTargetChange(event.target.value)}
                  onBlur={() => setTargetTouched(true)}
                  placeholder={t("hostWizard.targetPlaceholder")}
                  spellCheck={false}
                  autoFocus
                />
              </Field>
              <Field
                label={t("hostForm.name")}
                hint={t("hostWizard.nameAutoHint")}
                error={errorText("name")}
              >
                <input
                  className={`input${errors.name ? " invalid" : ""}`}
                  value={form.name}
                  onChange={(event) =>
                    updateAddressField("name", event.target.value)
                  }
                />
              </Field>
              <Field
                label={t("hostForm.username")}
                required
                error={errorText("username")}
              >
                <input
                  className={`input${errors.username ? " invalid" : ""}`}
                  value={form.username}
                  onChange={(event) =>
                    updateAddressField("username", event.target.value)
                  }
                  autoComplete="off"
                />
              </Field>
              <Field
                label={t("hostForm.hostname")}
                required
                error={errorText("hostname")}
              >
                <input
                  className={`input mono${errors.hostname ? " invalid" : ""}`}
                  value={form.hostname}
                  onChange={(event) =>
                    updateAddressField("hostname", event.target.value)
                  }
                  placeholder="example.com"
                  spellCheck={false}
                />
              </Field>
              <Field
                label={t("hostForm.port")}
                required
                error={errorText("port")}
              >
                <input
                  className={`input${errors.port ? " invalid" : ""}`}
                  type="number"
                  min={1}
                  max={65535}
                  value={form.port}
                  onChange={(event) =>
                    updateAddressField("port", event.target.value)
                  }
                />
              </Field>
            </div>
          </FormSection>

          <details
            className="wizard-advanced"
            open={advancedOpen}
            onToggle={(event) => setAdvancedOpen(event.currentTarget.open)}
          >
            <summary>
              <span>{t("hostWizard.advanced")}</span>
              <small>{t("hostWizard.advancedHint")}</small>
            </summary>
            <div className="wizard-advanced-body">
              <div className="form-grid">
                <Field label={t("hostForm.group")}>
                  <select
                    className="select"
                    value={form.groupId}
                    onChange={(event) =>
                      updateAdvanced("groupId", event.target.value)
                    }
                  >
                    <option value="">{t("hosts.unassigned")}</option>
                    {groups.map((group) => (
                      <option key={group.id} value={group.id}>
                        {group.name} ({group.host_count})
                      </option>
                    ))}
                  </select>
                </Field>
                <Field
                  label={t("hostForm.tags")}
                  hint={t("hostForm.tagsHint")}
                  error={errorText("tagsText")}
                >
                  <input
                    className={`input${errors.tagsText ? " invalid" : ""}`}
                    value={form.tagsText}
                    onChange={(event) =>
                      updateAdvanced("tagsText", event.target.value)
                    }
                    placeholder="prod, web, edge"
                  />
                </Field>
                <Field
                  label={t("hostForm.jumpHosts")}
                  hint={t("hostWizard.jumpsHint")}
                  error={errorText("jumpHostIds")}
                  className="span-2"
                >
                  {allHosts.length === 0 ? (
                    <div className="muted wizard-empty-note">
                      {t("common.noData")}
                    </div>
                  ) : (
                    <div className="wizard-jump-list">
                      {allHosts.map((candidate) => {
                        const jumpIndex = form.jumpHostIds.indexOf(candidate.id);
                        return (
                          <label
                            key={candidate.id}
                            className={`wizard-jump-item${jumpIndex >= 0 ? " active" : ""}`}
                          >
                            <input
                              type="checkbox"
                              checked={jumpIndex >= 0}
                              onChange={() => toggleJump(candidate.id)}
                            />
                            {jumpIndex >= 0 ? (
                              <span className="jump-index">{jumpIndex + 1}</span>
                            ) : null}
                            <span className="wizard-jump-name">
                              {candidate.name}
                            </span>
                            <span className="muted mono">
                              {candidate.hostname}:{candidate.port}
                            </span>
                          </label>
                        );
                      })}
                    </div>
                  )}
                </Field>
                <Field
                  label={t("hostForm.proxyUrl")}
                  hint={t("hostForm.proxyUrlHint")}
                  error={errorText("proxyUrl")}
                >
                  <input
                    className={`input mono${errors.proxyUrl ? " invalid" : ""}`}
                    value={form.proxyUrl}
                    onChange={(event) =>
                      updateAdvanced("proxyUrl", event.target.value)
                    }
                    placeholder="socks5://user@proxy.example:1080"
                    spellCheck={false}
                  />
                </Field>
                <Field
                  label={t("hostForm.proxyCredential")}
                  error={errorText("proxyCredentialRef")}
                >
                  <select
                    className={`select${errors.proxyCredentialRef ? " invalid" : ""}`}
                    value={form.proxyCredentialRef}
                    onChange={(event) =>
                      updateAdvanced("proxyCredentialRef", event.target.value)
                    }
                  >
                    <option value="">{t("hostForm.credentialNone")}</option>
                    {form.proxyCredentialRef &&
                    !proxyCredentials.some(
                      (item) => item.id === form.proxyCredentialRef,
                    ) ? (
                      <option value={form.proxyCredentialRef}>
                        {t("common.unknown")} ·{" "}
                        {shortId(form.proxyCredentialRef, 10)}
                      </option>
                    ) : null}
                    {proxyCredentials.map((item) => (
                      <option key={item.id} value={item.id}>
                        {item.label}
                      </option>
                    ))}
                  </select>
                </Field>
                <Field
                  label={t("hostForm.networkNode")}
                  hint={t("hostForm.networkNodeHint")}
                  error={errorText("networkNodeId")}
                >
                  <input
                    className={`input mono${errors.networkNodeId ? " invalid" : ""}`}
                    value={form.networkNodeId}
                    onChange={(event) =>
                      updateAdvanced("networkNodeId", event.target.value)
                    }
                    placeholder="node_…"
                    spellCheck={false}
                  />
                </Field>
                <Field
                  label={t("hostForm.encoding")}
                  error={errorText("encoding")}
                >
                  <select
                    className="select"
                    value={form.encoding}
                    onChange={(event) =>
                      updateAdvanced("encoding", event.target.value)
                    }
                  >
                    {ENCODINGS.map((encoding) => (
                      <option key={encoding} value={encoding}>
                        {encoding}
                      </option>
                    ))}
                  </select>
                </Field>
                <Field
                  label={t("hostForm.connectTimeout")}
                  error={errorText("connectTimeoutMs")}
                >
                  <input
                    className={`input${errors.connectTimeoutMs ? " invalid" : ""}`}
                    type="number"
                    value={form.connectTimeoutMs}
                    onChange={(event) =>
                      updateAdvanced("connectTimeoutMs", event.target.value)
                    }
                  />
                </Field>
                <Field
                  label={t("hostForm.keepaliveInterval")}
                  error={errorText("keepaliveIntervalS")}
                >
                  <input
                    className={`input${errors.keepaliveIntervalS ? " invalid" : ""}`}
                    type="number"
                    value={form.keepaliveIntervalS}
                    onChange={(event) =>
                      updateAdvanced("keepaliveIntervalS", event.target.value)
                    }
                  />
                </Field>
                <Field
                  label={t("hostForm.keepaliveMaxMisses")}
                  error={errorText("keepaliveMaxMisses")}
                >
                  <input
                    className={`input${errors.keepaliveMaxMisses ? " invalid" : ""}`}
                    type="number"
                    value={form.keepaliveMaxMisses}
                    onChange={(event) =>
                      updateAdvanced("keepaliveMaxMisses", event.target.value)
                    }
                  />
                </Field>
                <Field
                  label={t("hostForm.hostKeyPolicy")}
                  error={errorText("hostKeyPolicy")}
                >
                  <select
                    className="select"
                    value={form.hostKeyPolicy}
                    onChange={(event) =>
                      updateAdvanced(
                        "hostKeyPolicy",
                        event.target.value as HostFormState["hostKeyPolicy"],
                      )
                    }
                  >
                    {HOST_KEY_POLICIES.map((policy) => (
                      <option key={policy} value={policy}>
                        {t(
                          `hostForm.hostKeyPolicy${
                            policy === "accept_new"
                              ? "AcceptNew"
                              : policy === "strict"
                                ? "Strict"
                                : "Insecure"
                          }` as Parameters<typeof t>[0],
                        )}
                      </option>
                    ))}
                  </select>
                </Field>
              </div>
            </div>
          </details>
        </div>
      ) : null}

      {step === "auth" ? (
        <div className="form-tab-panel wizard-panel">
          <FormSection
            title={t("hostWizard.authTitle")}
            description={t("hostWizard.authDesc")}
          >
            <div className="segment-control wizard-auth-modes" role="radiogroup" aria-label={t("hostWizard.authMethod")}>
              {AUTH_MODES.map((mode) => (
                <button
                  key={mode.id}
                  type="button"
                  role="radio"
                  aria-checked={auth.mode === mode.id}
                  className={`segment-button${auth.mode === mode.id ? " active" : ""}`}
                  onClick={() => changeAuthMode(mode.id)}
                  disabled={busy}
                >
                  {t(mode.key as Parameters<typeof t>[0])}
                </button>
              ))}
            </div>

            {auth.mode === "none" ? (
              <div className="inline-info">{t("hostWizard.authNoneHint")}</div>
            ) : null}

            {auth.mode === "existing" ? (
              loginOptions.length === 0 && !importedCredentialRef.current ? (
                <div className="inline-warning">
                  {t("hostWizard.noExisting")}
                  {errorText("existingCredentialId") ? (
                    <div className="field-error">
                      {errorText("existingCredentialId")}
                    </div>
                  ) : null}
                </div>
              ) : (
                <Field
                  label={t("hostWizard.selectExisting")}
                  required
                  error={errorText("existingCredentialId")}
                >
                  <select
                    className={`select${errors.existingCredentialId ? " invalid" : ""}`}
                    value={auth.existingCredentialId}
                    onChange={(event) => {
                      const value = event.target.value;
                      setAuth((current) => ({
                        ...current,
                        existingCredentialId: value,
                      }));
                      clearError("existingCredentialId");
                    }}
                  >
                    <option value="">{t("hostWizard.selectExisting")}</option>
                    {auth.existingCredentialId &&
                    !loginOptions.some(
                      (item) => item.id === auth.existingCredentialId,
                    ) ? (
                      <option value={auth.existingCredentialId}>
                        {importedCredentialLabel ||
                          `${t("common.unknown")} · ${shortId(
                            auth.existingCredentialId,
                            10,
                          )}`}
                      </option>
                    ) : null}
                    {loginOptions.map((item) => (
                      <option key={item.id} value={item.id}>
                        {item.label} ·{" "}
                        {t(
                          `credKind.${item.kind}` as Parameters<typeof t>[0],
                        )}
                      </option>
                    ))}
                  </select>
                </Field>
              )
            ) : null}

            {auth.mode === "password" ? (
              <div className="form-grid">
                <Field
                  label={t("hostWizard.passwordLabel")}
                  required
                  error={errorText("password")}
                  className="span-2"
                >
                  <div className="wizard-secret-row">
                    <input
                      className={`input${errors.password ? " invalid" : ""}`}
                      type={showSecret ? "text" : "password"}
                      value={auth.password}
                      onChange={(event) => {
                        const value = event.target.value;
                        secretVersionRef.current += 1;
                        setAuth((current) => ({
                          ...current,
                          password: value,
                        }));
                        clearError("password");
                      }}
                      placeholder={t("hostWizard.passwordPlaceholder")}
                      autoComplete="new-password"
                    />
                    <button
                      type="button"
                      className="btn secondary"
                      onClick={() => setShowSecret((value) => !value)}
                      aria-label={
                        showSecret
                          ? t("hostWizard.hideSecret")
                          : t("hostWizard.showSecret")
                      }
                    >
                      {showSecret ? <EyeOff size={14} /> : <Eye size={14} />}
                      {showSecret
                        ? t("hostWizard.hideSecret")
                        : t("hostWizard.showSecret")}
                    </button>
                  </div>
                </Field>
                <Field
                  label={t("hostWizard.credentialLabel")}
                  required
                  error={errorText("label")}
                  className="span-2"
                >
                  <input
                    className={`input${errors.label ? " invalid" : ""}`}
                    value={auth.label}
                    onChange={(event) => {
                      const value = event.target.value;
                      secretVersionRef.current += 1;
                      setAuth((current) => ({ ...current, label: value }));
                      clearError("label");
                    }}
                    placeholder={t("hostWizard.credentialLabelPlaceholder", {
                      host: form.hostname || "SSH",
                    })}
                  />
                </Field>
              </div>
            ) : null}

            {auth.mode === "privateKey" ? (
              <div className="form-grid">
                <Field
                  label={t("hostWizard.privateKeyLabel")}
                  required
                  error={errorText("privateKey")}
                  className="span-2"
                >
                  <textarea
                    className={`textarea mono${errors.privateKey ? " invalid" : ""}`}
                    rows={6}
                    value={auth.privateKey}
                    onChange={(event) => {
                      const value = event.target.value;
                      secretVersionRef.current += 1;
                      setAuth((current) => ({
                        ...current,
                        privateKey: value,
                      }));
                      clearError("privateKey");
                    }}
                    placeholder={t("hostWizard.privateKeyPlaceholder")}
                    spellCheck={false}
                  />
                </Field>
                <div className="span-2 row wrap">
                  <label className="btn sm secondary">
                    <Upload size={13} />
                    {t("hostWizard.privateKeyFile")}
                    <input
                      type="file"
                      hidden
                      onChange={(event) => {
                        void handleKeyFile(event.target.files?.[0]);
                        event.target.value = "";
                      }}
                    />
                  </label>
                </div>
                <Field
                  label={t("hostWizard.passphraseLabel")}
                  error={errorText("passphrase")}
                >
                  <div className="wizard-secret-row">
                    <input
                      className="input"
                      type={showSecret ? "text" : "password"}
                      value={auth.passphrase}
                      onChange={(event) => {
                        secretVersionRef.current += 1;
                        setAuth((current) => ({
                          ...current,
                          passphrase: event.target.value,
                        }));
                      }}
                      autoComplete="new-password"
                    />
                    <button
                      type="button"
                      className="btn secondary"
                      onClick={() => setShowSecret((value) => !value)}
                      aria-label={
                        showSecret
                          ? t("hostWizard.hideSecret")
                          : t("hostWizard.showSecret")
                      }
                    >
                      {showSecret ? <EyeOff size={14} /> : <Eye size={14} />}
                    </button>
                  </div>
                </Field>
                <Field
                  label={t("hostWizard.credentialLabel")}
                  required
                  error={errorText("label")}
                >
                  <input
                    className={`input${errors.label ? " invalid" : ""}`}
                    value={auth.label}
                    onChange={(event) => {
                      const value = event.target.value;
                      secretVersionRef.current += 1;
                      setAuth((current) => ({ ...current, label: value }));
                      clearError("label");
                    }}
                    placeholder={t("hostWizard.keyLabelPlaceholder", {
                      host: form.hostname || "SSH",
                    })}
                  />
                </Field>
              </div>
            ) : null}

            <div className="wizard-test-box">
              <div className="wizard-test-note">
                <KeyRound size={13} />
                <span>{t("hostWizard.testSaveNote")}</span>
              </div>
              {testError ? (
                <InlineError message={testError} />
              ) : null}
              {activeTestOperation ? (
                <div className="test-panel">
                  <div className="test-panel-head">
                    <span className="row">
                      <ShieldCheck size={14} />
                      {t("hostWizard.testResult")}
                    </span>
                    <StatusBadge
                      tone={operationTone(activeTestOperation.status)}
                      dot
                      pulse={testRunning}
                    >
                      {t(
                        `status.${activeTestOperation.status}` as Parameters<
                          typeof t
                        >[0],
                      )}
                    </StatusBadge>
                  </div>
                  {testRunning ? (
                    <div className="progress-row">
                      <ProgressBar
                        value={activeTestOperation.progress ?? 0.2}
                        animated
                      />
                      <span className="muted" style={{ fontSize: 10 }}>
                        {activeTestOperation.message ??
                          t("hostWizard.testing")}
                      </span>
                    </div>
                  ) : null}
                  {activeTestOperation.error ? (
                    <InlineError
                      message={`[${activeTestOperation.error.code}] ${activeTestOperation.error.message}`}
                    />
                  ) : null}
                  {testResult ? (
                    <div className="test-facts">
                      {testResult.reachable !== undefined ? (
                        <div className="test-fact">
                          <span>{t("hosts.testReachable")}</span>
                          <strong>
                            {testResult.reachable
                              ? t("common.yes")
                              : t("common.no")}
                          </strong>
                        </div>
                      ) : null}
                      {testResult.authenticated !== undefined ? (
                        <div className="test-fact">
                          <span>{t("hosts.testAuthenticated")}</span>
                          <strong>
                            {testResult.authenticated
                              ? t("common.yes")
                              : t("common.no")}
                          </strong>
                        </div>
                      ) : null}
                      {typeof testResult.latency_ms === "number" ? (
                        <div className="test-fact">
                          <span>{t("hosts.testLatency")}</span>
                          <strong>
                            {formatDuration(testResult.latency_ms)}
                          </strong>
                        </div>
                      ) : null}
                      {typeof testResult.error_code === "string" ? (
                        <div className="test-fact">
                          <span>{t("common.error")}</span>
                          <strong className="text-danger">
                            {testResult.error_code}
                          </strong>
                        </div>
                      ) : null}
                      {typeof testResult.error === "string" ? (
                        <div
                          className="test-fact"
                          style={{ gridColumn: "1 / -1" }}
                        >
                          <span>{t("common.error")}</span>
                          <strong className="text-danger">
                            {testResult.error}
                          </strong>
                        </div>
                      ) : null}
                    </div>
                  ) : null}
                  {testPassed ? (
                    <div className="inline-success">
                      {t("hostWizard.testPassed")}
                    </div>
                  ) : null}
                  {testFailed ? (
                    <div className="inline-warning">
                      {t("hostWizard.testFailed")}
                    </div>
                  ) : null}
                </div>
              ) : null}
            </div>
          </FormSection>
        </div>
      ) : null}

      {step === "confirm" ? (
        <div className="form-tab-panel wizard-panel">
          <FormSection
            title={t("hostWizard.confirmTitle")}
            description={t("hostWizard.confirmDesc")}
          >
            <dl className="wizard-summary">
              <div className="wizard-summary-row">
                <dt>{t("hostWizard.summaryAddress")}</dt>
                <dd className="mono">
                  {formatSshTarget(form.username, form.hostname, form.port)}
                </dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("hostForm.name")}</dt>
                <dd>{form.name}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("hostWizard.summaryAuth")}</dt>
                <dd>{summaryAuth}</dd>
              </div>
              <div className="wizard-summary-row">
                <dt>{t("hostWizard.summaryAdvanced")}</dt>
                <dd>{summaryAdvanced}</dd>
              </div>
            </dl>
            <label className="checkbox-row wizard-open-row">
              <input
                type="checkbox"
                checked={openAfterSave}
                onChange={(event) => setOpenAfterSave(event.target.checked)}
              />
              <span>{t("hostWizard.openAfterSave")}</span>
            </label>
          </FormSection>
        </div>
      ) : null}

    </Modal>
  );
}
