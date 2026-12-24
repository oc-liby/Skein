import { useEffect, useRef, useState } from "react";
import type { Group } from "../../api/types";
import { daemonApi } from "../../api/daemon";
import { errorMessage } from "../../api/client";
import { useI18n } from "../../i18n";
import { useAppStore } from "../../state/store";
import { newIdempotencyKey } from "../../utils/ids";
import { Field, FormSection, InlineError, Modal } from "../../components/ui";

export function GroupDialog({
  group,
  onClose,
  onSaved,
}: {
  group: Group | null;
  onClose: () => void;
  onSaved: (group: Group) => void;
}) {
  const { t } = useI18n();
  const { showToast } = useAppStore();
  const [name, setName] = useState(group?.name ?? "");
  const [description, setDescription] = useState(group?.description ?? "");
  const [sortOrder, setSortOrder] = useState(String(group?.sort_order ?? 0));
  const [error, setError] = useState<string | null>(null);
  const [nameError, setNameError] = useState<string | null>(null);
  const [sortError, setSortError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const lastSubmit = useRef<{ signature: string; key: string } | null>(null);

  useEffect(() => {
    if (!group) {
      setName("");
      setDescription("");
      setSortOrder("0");
    }
  }, [group]);

  const handleSave = async () => {
    const trimmed = name.trim();
    let invalid = false;
    if (!trimmed) {
      setNameError(t("validation.required"));
      invalid = true;
    } else if ([...trimmed].length > 64) {
      setNameError(t("validation.groupNameTooLong"));
      invalid = true;
    } else {
      setNameError(null);
    }
    if (description.trim().length > 512) {
      setError(t("validation.descriptionTooLong"));
      invalid = true;
    }
    const sort = Number(sortOrder);
    if (
      !Number.isInteger(sort) ||
      sort < -1_000_000 ||
      sort > 1_000_000
    ) {
      setSortError(t("validation.groupSortOrder"));
      invalid = true;
    } else {
      setSortError(null);
    }
    if (invalid) return;
    setSaving(true);
    setError(null);
    try {
      const payload = {
        name: trimmed,
        description: description.trim() || null,
        sort_order: sort,
      };
      const signature = JSON.stringify(payload);
      if (!lastSubmit.current || lastSubmit.current.signature !== signature) {
        lastSubmit.current = {
          signature,
          key: newIdempotencyKey(group ? "gui-group-update" : "gui-group-create"),
        };
      }
      const saved = group
        ? await daemonApi.groupUpdate(
            group.id,
            group.revision,
            payload,
            { idempotency_key: lastSubmit.current.key },
          )
        : await daemonApi.groupCreate(payload, {
            idempotency_key: lastSubmit.current.key,
          });
      showToast({ tone: "success", title: t("common.success") });
      onSaved(saved);
    } catch (caught) {
      setError(errorMessage(caught));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      title={group ? t("hosts.groupEditTitle") : t("hosts.groupCreateTitle")}
      size="sm"
      onClose={onClose}
      footer={
        <>
          <button type="button" className="btn secondary" onClick={onClose} disabled={saving}>
            {t("common.cancel")}
          </button>
          <button type="button" className="btn primary" onClick={handleSave} disabled={saving}>
            {saving ? <span className="spinner small" /> : null}
            {group ? t("common.save") : t("common.create")}
          </button>
        </>
      }
    >
      {error ? (
        <div className="editor-error">
          <InlineError message={error} />
        </div>
      ) : null}
      <FormSection title={t("hosts.groups")}>
        <div className="stack">
          <Field label={t("hosts.groupName")} required error={nameError}>
            <input
              className={`input${nameError ? " invalid" : ""}`}
              value={name}
              onChange={(event) => setName(event.target.value)}
              autoFocus
            />
          </Field>
          <Field label={t("hosts.groupDescription")}>
            <textarea
              className="textarea"
              value={description}
              onChange={(event) => setDescription(event.target.value)}
              rows={3}
            />
          </Field>
          <Field label={t("hosts.groupSortOrder")} error={sortError}>
            <input
              className={`input${sortError ? " invalid" : ""}`}
              type="number"
              value={sortOrder}
              onChange={(event) => setSortOrder(event.target.value)}
            />
          </Field>
        </div>
      </FormSection>
    </Modal>
  );
}
