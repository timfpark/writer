import { AlertTriangle, Check, ChevronDown, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useId, useState } from "react";
import {
  Button,
  Dialog,
  Form,
  Heading,
  Input,
  Label,
  ListBox,
  ListBoxItem,
  Modal,
  ModalOverlay,
  Popover,
  Select,
  SelectValue,
  Text,
  TextField,
  type Key,
} from "react-aria-components";
import type {
  AvailableModel,
  ModeModelSetting,
  PairWriterModelsResponse,
  ReplacePairWriterModelsRequest,
} from "../api/client";
import { ServiceError } from "../api/queries";
import { serviceAssistant } from "./conversation";
import styles from "./ModelSettingsDialog.module.css";

type ModeKey = "conversation" | "pauseReview" | "review";

interface ModeDescriptor {
  key: ModeKey;
  label: string;
  description: string;
}

const MODES: readonly ModeDescriptor[] = [
  {
    key: "conversation",
    label: "Conversation",
    description:
      "Answers questions and discusses your draft in the Chat tab. Takes effect on the next message.",
  },
  {
    key: "pauseReview",
    label: "Short-pause review",
    description: "Runs quick craft checks during short pauses while you write.",
  },
  {
    key: "review",
    label: "Chapter review",
    description: "Runs deeper chapter-settled review and continuity checks.",
  },
];

function formatModelMeta(
  item: AvailableModel,
  machineMemoryGb: number | null,
): string {
  const parts: string[] = [];
  if (item.measured) {
    parts.push("ADR 0010 measured");
    parts.push(`${item.measured.peakMemoryGb.toFixed(1)} GB peak`);
    if (item.measured.ttftSeconds !== null) {
      parts.push(`${item.measured.ttftSeconds.toFixed(1)} s first token`);
    }
    parts.push(`${item.measured.tokensPerSecond} tok/s`);
  } else {
    if (item.estimatedMemoryGb !== null) {
      parts.push(`~${item.estimatedMemoryGb.toFixed(1)} GB`);
    }
    if (item.parameterSize) {
      parts.push(item.parameterSize);
    }
    if (item.quantization) {
      parts.push(item.quantization);
    }
    if (parts.length === 0) {
      parts.push("Pulled model");
    }
  }
  if (item.exceedsMachineMemory && machineMemoryGb !== null) {
    parts.push(`Exceeds ${machineMemoryGb} GB machine`);
  }
  return parts.join(" · ");
}

function modelMatchesName(installed: string, configured: string): boolean {
  if (installed === configured) return true;
  if (!configured.includes(":") && installed.endsWith(":latest")) {
    return installed.slice(0, -":latest".length) === configured;
  }
  return false;
}

function modeStatusText(mode: ModeModelSetting): string {
  if (mode.ready) return "Ready";
  switch (mode.issue) {
    case "modelMissing":
      return "Not pulled";
    case "runtimeUnreachable":
      return "Unreachable";
    case "notConfigured":
      return "Not configured";
    default:
      return "Not ready";
  }
}

function describeSwitchError(
  error: unknown,
  modeLabel: string,
  modelName: string,
  provider: string | null,
): string {
  if (error instanceof ServiceError && error.problem) {
    if (error.problem.code === "validationFailed") {
      if (provider === "ollama") {
        return `Cannot choose “${modelName}” for ${modeLabel}: it has not been pulled in Ollama. Run \`ollama pull ${modelName}\` first, then refresh.`;
      }
      return `Cannot choose “${modelName}” for ${modeLabel}: ${error.problem.errors[0]?.detail ?? error.problem.detail}`;
    }
    if (error.problem.code === "unavailable") {
      return `Cannot switch ${modeLabel} right now: ${error.problem.detail}`;
    }
    return `Could not switch ${modeLabel}: ${error.problem.detail}`;
  }
  return `Could not reach the Writer service to switch ${modeLabel}.`;
}

export interface ModelSettingsApi {
  listPairWriterModels: (
    signal?: AbortSignal,
  ) => Promise<PairWriterModelsResponse>;
  replacePairWriterModels: (
    request: ReplacePairWriterModelsRequest,
    signal?: AbortSignal,
  ) => Promise<PairWriterModelsResponse>;
}

const defaultApi: ModelSettingsApi = {
  listPairWriterModels: (signal) =>
    serviceAssistant.listPairWriterModels
      ? serviceAssistant.listPairWriterModels(signal)
      : Promise.reject(new Error("Model listing is not available.")),
  replacePairWriterModels: (request, signal) =>
    serviceAssistant.replacePairWriterModels
      ? serviceAssistant.replacePairWriterModels(request, signal)
      : Promise.reject(new Error("Model switching is not available.")),
};

export interface ModelSettingsDialogProps {
  onClose: () => void;
  onModelsUpdated?: () => void;
  api?: ModelSettingsApi;
}

// Keyboard-operable modal for viewing pulled local models (with ADR 0010
// measured memory and speed) and switching each pair-writer mode at run time.
export function ModelSettingsDialog({
  onClose,
  onModelsUpdated,
  api = defaultApi,
}: ModelSettingsDialogProps) {
  const [data, setData] = useState<PairWriterModelsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [savingMode, setSavingMode] = useState<ModeKey | null>(null);
  const [switchError, setSwitchError] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState<string>("");
  const [customMode, setCustomMode] = useState<ModeKey>("conversation");
  const [customTag, setCustomTag] = useState<string>("");
  const customModeLabelId = useId();

  useEffect(() => {
    const controller = new AbortController();
    void api
      .listPairWriterModels(controller.signal)
      .then((result) => {
        if (controller.signal.aborted) return;
        setData(result);
        setLoadError(null);
      })
      .catch(() => {
        if (controller.signal.aborted) return;
        setLoadError("Could not load model settings from the Writer service.");
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => {
      controller.abort();
    };
  }, [api]);

  const handleRefresh = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const result = await api.listPairWriterModels();
      setData(result);
    } catch {
      setLoadError("Could not load model settings from the Writer service.");
    } finally {
      setLoading(false);
    }
  }, [api]);

  async function applyModeChange(mode: ModeKey, nextModel: string) {
    const trimmed = nextModel.trim();
    const descriptor = MODES.find((m) => m.key === mode) ?? MODES[0];
    if (!descriptor) return;
    if (!trimmed) {
      setSwitchError(
        `Enter a model tag for ${descriptor.label} before applying.`,
      );
      return;
    }

    setSavingMode(mode);
    setSwitchError(null);
    const body: ReplacePairWriterModelsRequest =
      mode === "conversation"
        ? { conversation: trimmed }
        : mode === "pauseReview"
          ? { pauseReview: trimmed }
          : { review: trimmed };

    try {
      const updated = await api.replacePairWriterModels(body);
      setData(updated);
      setAnnouncement(
        `Switched ${descriptor.label} model to ${trimmed}. Takes effect on the next request.`,
      );
      onModelsUpdated?.();
      if (mode === customMode && trimmed === customTag.trim()) {
        setCustomTag("");
      }
    } catch (error) {
      setSwitchError(
        describeSwitchError(
          error,
          descriptor.label,
          trimmed,
          data?.provider ?? null,
        ),
      );
    } finally {
      setSavingMode(null);
    }
  }

  function handleSelectChange(mode: ModeKey, key: Key | null) {
    if (typeof key !== "string" || !data) return;
    const current = data.settings[mode].model;
    if (current && modelMatchesName(key, current)) return;
    void applyModeChange(mode, key);
  }

  const runtimeUnavailable =
    data !== null && (!data.runtimeReachable || data.provider === null);
  const pulledCount = data?.items.length ?? 0;

  return (
    <ModalOverlay
      className={styles.overlay}
      isOpen
      isDismissable
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
    >
      <Modal className={styles.modal}>
        <Dialog className={styles.dialog}>
          <div className={styles.header}>
            <div className={styles.headerCopy}>
              <Heading slot="title" level={2} className={styles.title}>
                Model settings
              </Heading>
              <p className={styles.subtitle}>
                Choose from the local models pulled in your runtime. Changes
                take effect on the next message or review without restarting.
              </p>
            </div>
            <Button
              className={styles.refreshButton}
              isDisabled={loading || savingMode !== null}
              onPress={() => void handleRefresh()}
            >
              <RefreshCw aria-hidden size={14} />
              <span>{loading ? "Checking…" : "Refresh"}</span>
            </Button>
          </div>

          <output className={styles.srOnly} aria-live="polite">
            {announcement}
          </output>

          {data && data.machineMemoryGb !== null ? (
            <p className={styles.machineMeta}>
              {data.availableModelMemoryGb !== null
                ? `Machine memory: ${data.machineMemoryGb} GB · ADR 0010 model budget ~${data.availableModelMemoryGb.toFixed(1)} GB`
                : `Machine memory: ${data.machineMemoryGb} GB`}
            </p>
          ) : null}

          {loadError ? (
            <div className={styles.alertBanner} role="alert">
              <AlertTriangle
                aria-hidden
                size={16}
                className={styles.alertIcon}
              />
              <p className={styles.bannerText}>{loadError}</p>
            </div>
          ) : null}

          {data && data.provider === null ? (
            <output className={styles.warningBanner}>
              <AlertTriangle
                aria-hidden
                size={16}
                className={styles.alertIcon}
              />
              <p className={styles.bannerText}>
                {data.runtimeDetail ??
                  "No pair-writer provider is configured. Start the service with Ollama or the scripted provider."}
              </p>
            </output>
          ) : data && !data.runtimeReachable ? (
            <div className={styles.alertBanner} role="alert">
              <AlertTriangle
                aria-hidden
                size={16}
                className={styles.alertIcon}
              />
              <p className={styles.bannerText}>
                {data.runtimeDetail ??
                  "The local model runtime is unreachable. Start Ollama or check OLLAMA_HOST, then refresh."}
              </p>
            </div>
          ) : data && pulledCount === 0 ? (
            <output className={styles.warningBanner}>
              <AlertTriangle
                aria-hidden
                size={16}
                className={styles.alertIcon}
              />
              <p className={styles.bannerText}>
                {data.provider === "ollama"
                  ? `No models are pulled in Ollama yet. Pull a model with \`ollama pull ${data.settings.conversation.defaultModel ?? "gemma4:31b-mlx"}\`, then refresh.`
                  : "No models are currently available in the active provider."}
              </p>
            </output>
          ) : null}

          {data?.combinedMemoryWarning ? (
            <output className={styles.warningBanner}>
              <AlertTriangle
                aria-hidden
                size={16}
                className={styles.alertIcon}
              />
              <p className={styles.bannerText}>{data.combinedMemoryWarning}</p>
            </output>
          ) : null}

          {switchError ? (
            <div className={styles.alertBanner} role="alert">
              <AlertTriangle
                aria-hidden
                size={16}
                className={styles.alertIcon}
              />
              <p className={styles.bannerText}>{switchError}</p>
            </div>
          ) : null}

          {loading && !data ? (
            <p className={styles.loadingText}>Checking installed models…</p>
          ) : data ? (
            <>
              <div className={styles.modes}>
                {MODES.map((descriptor) => {
                  const setting = data.settings[descriptor.key];
                  const matchedInstalled = setting.model
                    ? data.items.find((item) =>
                        modelMatchesName(item.name, setting.model ?? ""),
                      )
                    : undefined;
                  const selectValue = matchedInstalled?.name ?? null;
                  const selectDisabled =
                    runtimeUnavailable ||
                    pulledCount === 0 ||
                    savingMode !== null;

                  return (
                    <section
                      key={descriptor.key}
                      className={styles.modeCard}
                      aria-label={descriptor.label}
                    >
                      <div className={styles.modeHeader}>
                        <div className={styles.modeTitleGroup}>
                          <h3 className={styles.modeTitle}>
                            {descriptor.label}
                          </h3>
                          <p className={styles.modeDescription}>
                            {descriptor.description}
                          </p>
                        </div>
                        <span
                          className={styles.statusPill}
                          data-ready={setting.ready ? "true" : "false"}
                        >
                          {modeStatusText(setting)}
                        </span>
                      </div>

                      <Select
                        className={styles.select}
                        selectedKey={selectValue}
                        isDisabled={selectDisabled}
                        onSelectionChange={(key) =>
                          handleSelectChange(descriptor.key, key)
                        }
                      >
                        <Label className={styles.srOnly}>
                          {`${descriptor.label} model`}
                        </Label>
                        <Button className={styles.selectTrigger}>
                          <SelectValue className={styles.selectValue}>
                            {({ isPlaceholder }) =>
                              isPlaceholder
                                ? setting.model
                                  ? `${setting.model} (not pulled)`
                                  : "No model selected"
                                : (matchedInstalled?.name ??
                                  setting.model ??
                                  "")
                            }
                          </SelectValue>
                          <ChevronDown
                            aria-hidden
                            size={15}
                            className={styles.chevron}
                          />
                        </Button>
                        <Popover
                          className={styles.popover}
                          placement="bottom start"
                          offset={4}
                        >
                          <ListBox className={styles.listBox}>
                            {data.items.map((item) => {
                              const isDefault =
                                setting.defaultModel !== null &&
                                modelMatchesName(
                                  item.name,
                                  setting.defaultModel,
                                );
                              const meta = formatModelMeta(
                                item,
                                data.machineMemoryGb,
                              );
                              return (
                                <ListBoxItem
                                  key={item.name}
                                  id={item.name}
                                  textValue={`${item.name} ${meta}`}
                                  className={styles.listItem}
                                >
                                  {({ isSelected }) => (
                                    <>
                                      <div className={styles.optionBody}>
                                        <span className={styles.optionName}>
                                          <span>{item.name}</span>
                                          {isDefault ? (
                                            <span className={styles.defaultTag}>
                                              Default
                                            </span>
                                          ) : null}
                                        </span>
                                        <Text
                                          slot="description"
                                          className={styles.optionMeta}
                                        >
                                          {meta}
                                        </Text>
                                      </div>
                                      {isSelected ? (
                                        <Check
                                          aria-hidden
                                          size={15}
                                          className={styles.checkIcon}
                                        />
                                      ) : null}
                                    </>
                                  )}
                                </ListBoxItem>
                              );
                            })}
                          </ListBox>
                        </Popover>
                      </Select>

                      {matchedInstalled ? (
                        <p className={styles.selectedMeta}>
                          {formatModelMeta(
                            matchedInstalled,
                            data.machineMemoryGb,
                          )}
                        </p>
                      ) : null}

                      {!setting.ready && setting.detail ? (
                        <output className={styles.modeWarning}>
                          {setting.detail}
                        </output>
                      ) : null}

                      {setting.memoryWarning ? (
                        <output className={styles.modeWarning}>
                          {setting.memoryWarning}
                        </output>
                      ) : null}
                    </section>
                  );
                })}
              </div>

              {data.provider !== null ? (
                <section className={styles.customSection}>
                  <h3 className={styles.customTitle}>Use another model tag</h3>
                  <p className={styles.customHint}>
                    Enter any pulled model tag to validate it against your
                    runtime before switching. Models that have not been pulled
                    are rejected with setup instructions.
                  </p>
                  <Form
                    className={styles.customForm}
                    onSubmit={(event) => {
                      event.preventDefault();
                      void applyModeChange(customMode, customTag);
                    }}
                  >
                    <Select
                      className={styles.customModeSelect}
                      aria-labelledby={customModeLabelId}
                      selectedKey={customMode}
                      isDisabled={runtimeUnavailable || savingMode !== null}
                      onSelectionChange={(key) => {
                        if (
                          key === "conversation" ||
                          key === "pauseReview" ||
                          key === "review"
                        ) {
                          setCustomMode(key);
                        }
                      }}
                    >
                      <Label id={customModeLabelId} className={styles.srOnly}>
                        Mode to update
                      </Label>
                      <Button className={styles.selectTrigger}>
                        <SelectValue className={styles.selectValue} />
                        <ChevronDown
                          aria-hidden
                          size={15}
                          className={styles.chevron}
                        />
                      </Button>
                      <Popover
                        className={styles.popover}
                        placement="top start"
                        offset={4}
                      >
                        <ListBox className={styles.listBox}>
                          {MODES.map((m) => (
                            <ListBoxItem
                              key={m.key}
                              id={m.key}
                              textValue={m.label}
                              className={styles.listItem}
                            >
                              {({ isSelected }) => (
                                <>
                                  <span>{m.label}</span>
                                  {isSelected ? (
                                    <Check
                                      aria-hidden
                                      size={14}
                                      className={styles.checkIcon}
                                    />
                                  ) : null}
                                </>
                              )}
                            </ListBoxItem>
                          ))}
                        </ListBox>
                      </Popover>
                    </Select>

                    <TextField
                      className={styles.customField}
                      value={customTag}
                      onChange={setCustomTag}
                      isDisabled={runtimeUnavailable || savingMode !== null}
                    >
                      <Label className={styles.srOnly}>Model tag</Label>
                      <Input
                        className={styles.customInput}
                        placeholder="e.g. gemma4:31b-mlx"
                        autoComplete="off"
                        spellCheck={false}
                      />
                    </TextField>

                    <Button
                      type="submit"
                      className={styles.applyButton}
                      isDisabled={
                        runtimeUnavailable ||
                        savingMode !== null ||
                        !customTag.trim()
                      }
                    >
                      {savingMode !== null ? "Applying…" : "Apply"}
                    </Button>
                  </Form>
                </section>
              ) : null}
            </>
          ) : null}

          <div className={styles.footer}>
            <Button slot="close" className={styles.closeButton}>
              Close
            </Button>
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
