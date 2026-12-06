import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle, Check, ChevronDown, Download } from "lucide-react";
import { useState } from "react";
import {
  Button,
  Form,
  Input,
  Label,
  ListBox,
  ListBoxItem,
  Popover,
  Select,
  SelectValue,
  Text,
  TextField,
  type Key,
} from "react-aria-components";
import {
  deletePairWriterAbTrial,
  exportPairWriterAbStats,
  pairWriterAbStatsQueryOptions,
  pairWriterAbTrialQueryOptions,
  pairWriterPromptsQueryOptions,
  replacePairWriterAbTrial,
  replacePairWriterPrompts,
} from "../api/abQueries";
import type {
  AbTrialMode,
  AvailablePrompt,
  PairWriterModelsResponse,
  PromptMode,
  ReplacePairWriterAbTrialRequest,
  ReplacePairWriterPromptsRequest,
} from "../api/client";
import {
  pairWriterModelsQueryOptions,
  replacePairWriterModels,
  ServiceError,
} from "../api/queries";
import styles from "./ModelSettingsDialog.module.css";

const PROMPT_MODES: readonly {
  key: PromptMode;
  label: string;
  description: string;
}[] = [
  {
    key: "conversation",
    label: "Conversation",
    description:
      "Prompt template used for Chat replies. Takes effect on the next message.",
  },
  {
    key: "pauseReview",
    label: "Short-pause review",
    description: "Prompt template used for short typing-pause prose reviews.",
  },
  {
    key: "review",
    label: "Chapter review",
    description: "Prompt template used for chapter-settled continuity checks.",
  },
];

const TRIAL_MODE_LABELS: Record<AbTrialMode, string> = {
  conversation: "Conversation",
  pauseReview: "Short-pause review",
  review: "Chapter review",
};

function formatPromptMeta(item: AvailablePrompt): string {
  const parts = [
    item.version,
    item.source === "directory" ? "Custom directory" : "Embedded",
  ];
  if (item.isDefault) parts.push("Default");
  return parts.join(" · ");
}

function formatMs(ms: number | null): string {
  if (ms === null) return "n/a";
  if (ms < 1_000) return `${ms} ms`;
  return `${(ms / 1_000).toFixed(2)} s`;
}

function formatLatencyPair(
  ttftMs: number | null,
  totalMs: number | null,
): string {
  if (ttftMs !== null && totalMs !== null) {
    return `${formatMs(ttftMs)} / ${formatMs(totalMs)}`;
  }
  if (ttftMs !== null) return formatMs(ttftMs);
  return formatMs(totalMs);
}

function formatWinRate(rate: number | null): string {
  if (rate === null) return "n/a";
  return `${Math.round(rate * 100)}%`;
}

function describeProblem(error: unknown, fallback: string): string {
  if (error instanceof ServiceError && error.problem) {
    return error.problem.errors[0]?.detail ?? error.problem.detail;
  }
  return fallback;
}

export function PromptsTabPanel({
  active,
  onAnnounce,
  onUpdated,
}: {
  active: boolean;
  onAnnounce: (msg: string) => void;
  onUpdated?: () => void;
}) {
  const queryClient = useQueryClient();
  const promptsQuery = useQuery({
    ...pairWriterPromptsQueryOptions,
    enabled: active,
  });
  const switchMutation = useMutation({
    mutationFn: (body: ReplacePairWriterPromptsRequest) =>
      replacePairWriterPrompts(body),
  });
  const [savingMode, setSavingMode] = useState<PromptMode | null>(null);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  const data = promptsQuery.data ?? null;

  async function applyPromptChange(mode: PromptMode, nextPrompt: string) {
    setSavingMode(mode);
    setErrorMessage(null);
    const body: ReplacePairWriterPromptsRequest =
      mode === "conversation"
        ? { conversation: nextPrompt }
        : mode === "pauseReview"
          ? { pauseReview: nextPrompt }
          : { review: nextPrompt };
    try {
      const updated = await switchMutation.mutateAsync(body);
      queryClient.setQueryData(pairWriterPromptsQueryOptions.queryKey, updated);
      void queryClient.invalidateQueries({
        queryKey: pairWriterAbTrialQueryOptions.queryKey,
      });
      const label =
        PROMPT_MODES.find((m) => m.key === mode)?.label ?? "Conversation";
      onAnnounce(`Switched ${label} prompt to ${nextPrompt}.`);
      onUpdated?.();
    } catch (error) {
      setErrorMessage(
        describeProblem(error, "Could not update the active prompt."),
      );
    } finally {
      setSavingMode(null);
    }
  }

  function handleSelect(mode: PromptMode, key: Key | null) {
    if (typeof key !== "string" || !data) return;
    if (data.settings[mode].prompt === key) return;
    void applyPromptChange(mode, key);
  }

  if (promptsQuery.isPending && !data) {
    return <p className={styles.loadingText}>Loading prompt catalog…</p>;
  }
  if (promptsQuery.isError) {
    return (
      <div className={styles.alertBanner} role="alert">
        <AlertTriangle aria-hidden size={16} className={styles.alertIcon} />
        <p className={styles.bannerText}>
          Could not load prompt templates from the Writer service.
        </p>
      </div>
    );
  }
  if (!data) return null;

  return (
    <div className={styles.tabSection}>
      {errorMessage ? (
        <div className={styles.alertBanner} role="alert">
          <AlertTriangle aria-hidden size={16} className={styles.alertIcon} />
          <p className={styles.bannerText}>{errorMessage}</p>
        </div>
      ) : null}

      <div className={styles.modes}>
        {PROMPT_MODES.map((descriptor) => {
          const setting = data.settings[descriptor.key];
          const options = data.items.filter(
            (item) => item.mode === descriptor.key,
          );
          return (
            <section
              key={descriptor.key}
              className={styles.modeCard}
              aria-label={`${descriptor.label} prompt`}
            >
              <div className={styles.modeHeader}>
                <div className={styles.modeTitleGroup}>
                  <h3 className={styles.modeTitle}>{descriptor.label}</h3>
                  <p className={styles.modeDescription}>
                    {descriptor.description}
                  </p>
                </div>
                <span className={styles.statusPill} data-ready="true">
                  {setting.customized ? "Custom" : "Default"}
                </span>
              </div>

              <Select
                className={styles.select}
                selectedKey={setting.prompt}
                isDisabled={options.length === 0 || savingMode !== null}
                onSelectionChange={(key) => handleSelect(descriptor.key, key)}
              >
                <Label className={styles.srOnly}>
                  {`${descriptor.label} prompt`}
                </Label>
                <Button className={styles.selectTrigger}>
                  <SelectValue className={styles.selectValue}>
                    {() => setting.version}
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
                    {options.map((item) => {
                      const meta = formatPromptMeta(item);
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
                                  {item.isDefault ? (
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

              <p className={styles.selectedMeta}>
                {`Active version: ${setting.version}`}
              </p>
            </section>
          );
        })}
      </div>
    </div>
  );
}

const KEEP_BASELINE_KEY = "__keep_baseline__";

export function AbTrialTabPanel({
  active,
  modelsData,
  onAnnounce,
  onAbTrialUpdated,
}: {
  active: boolean;
  modelsData: PairWriterModelsResponse | null;
  onAnnounce: (msg: string) => void;
  onAbTrialUpdated?: (active: boolean) => void;
}) {
  const queryClient = useQueryClient();
  const trialQuery = useQuery({
    ...pairWriterAbTrialQueryOptions,
    enabled: active,
  });
  const promptsQuery = useQuery({
    ...pairWriterPromptsQueryOptions,
    enabled: active,
  });

  const [trialMode, setTrialMode] = useState<AbTrialMode>("conversation");
  const [challengerModel, setChallengerModel] =
    useState<string>(KEEP_BASELINE_KEY);
  const [challengerPrompt, setChallengerPrompt] =
    useState<string>(KEEP_BASELINE_KEY);
  const [samplingPercent, setSamplingPercent] = useState<string>("100");
  const [maxSamples, setMaxSamples] = useState<string>("10");
  const [durationHours, setDurationHours] = useState<string>("");
  const [saving, setSaving] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  const trialData = trialQuery.data ?? null;
  const promptsData = promptsQuery.data ?? null;
  const modePrompts = (promptsData?.items ?? []).filter(
    (item) => item.mode === trialMode,
  );
  const pulledModels = modelsData?.items ?? [];
  const activeBaselineModel =
    modelsData?.settings[trialMode].model ?? "Unconfigured";
  const activeBaselinePromptVersion =
    promptsData?.settings[trialMode].version ??
    (trialMode === "conversation"
      ? "conversation-grounded"
      : trialMode === "pauseReview"
        ? "pause-combined-focused"
        : "continuity-focused");
  const activeBaselinePromptName =
    promptsData?.settings[trialMode].prompt ?? activeBaselinePromptVersion;

  async function handleStartTrial() {
    setErrorMessage(null);
    const share = Number.parseInt(samplingPercent.trim(), 10);
    if (!Number.isFinite(share) || share < 1 || share > 100) {
      setErrorMessage("Sampling share must be between 1 and 100 percent.");
      return;
    }
    const samplesRaw = maxSamples.trim();
    const hoursRaw = durationHours.trim();
    const parsedSamples = samplesRaw ? Number.parseInt(samplesRaw, 10) : null;
    const parsedHours = hoursRaw ? Number.parseInt(hoursRaw, 10) : null;

    if (
      parsedSamples !== null &&
      (!Number.isFinite(parsedSamples) ||
        parsedSamples < 1 ||
        parsedSamples > 50)
    ) {
      setErrorMessage("Sample count must be between 1 and 50.");
      return;
    }
    if (
      parsedHours !== null &&
      (!Number.isFinite(parsedHours) || parsedHours < 1 || parsedHours > 168)
    ) {
      setErrorMessage("Trial period must be between 1 and 168 hours.");
      return;
    }
    if (parsedSamples === null && parsedHours === null) {
      setErrorMessage(
        "Set a sample count (1 to 50) or a period in hours (1 to 168) to keep trials short.",
      );
      return;
    }

    const body: ReplacePairWriterAbTrialRequest = {
      mode: trialMode,
      samplingPercent: share,
      ...(challengerModel !== KEEP_BASELINE_KEY ? { challengerModel } : {}),
      ...(challengerPrompt !== KEEP_BASELINE_KEY ? { challengerPrompt } : {}),
      ...(parsedSamples !== null ? { maxSamples: parsedSamples } : {}),
      ...(parsedHours !== null ? { durationHours: parsedHours } : {}),
    };

    setSaving(true);
    try {
      const updated = await replacePairWriterAbTrial(body);
      queryClient.setQueryData(pairWriterAbTrialQueryOptions.queryKey, updated);
      onAnnounce(
        `Started opt-in blind ${TRIAL_MODE_LABELS[trialMode]} A/B trial.`,
      );
      onAbTrialUpdated?.(updated.trial?.active ?? false);
    } catch (error) {
      setErrorMessage(
        describeProblem(
          error,
          `Could not start the ${TRIAL_MODE_LABELS[trialMode]} A/B trial.`,
        ),
      );
    } finally {
      setSaving(false);
    }
  }

  async function handleStopTrial() {
    setSaving(true);
    setErrorMessage(null);
    try {
      await deletePairWriterAbTrial();
      await trialQuery.refetch();
      onAnnounce("Stopped the A/B trial.");
      onAbTrialUpdated?.(false);
    } catch (error) {
      setErrorMessage(describeProblem(error, "Could not stop the A/B trial."));
    } finally {
      setSaving(false);
    }
  }

  if (trialQuery.isPending && !trialData) {
    return <p className={styles.loadingText}>Loading A/B trial status…</p>;
  }

  const currentTrial = trialData?.trial ?? null;

  return (
    <div className={styles.tabSection}>
      {errorMessage ? (
        <div className={styles.alertBanner} role="alert">
          <AlertTriangle aria-hidden size={16} className={styles.alertIcon} />
          <p className={styles.bannerText}>{errorMessage}</p>
        </div>
      ) : null}

      {currentTrial ? (
        <section className={styles.modeCard} aria-label="Current A/B trial">
          <div className={styles.modeHeader}>
            <div className={styles.modeTitleGroup}>
              <h3 className={styles.modeTitle}>
                {currentTrial.active
                  ? `Active ${TRIAL_MODE_LABELS[currentTrial.mode]} A/B trial`
                  : `Last ${TRIAL_MODE_LABELS[currentTrial.mode]} A/B trial`}
              </h3>
              <p className={styles.modeDescription}>
                {`Varies: ${currentTrial.varies} · ${currentTrial.samplingPercent}% of ${
                  currentTrial.mode === "conversation"
                    ? "chat turns"
                    : currentTrial.mode === "pauseReview"
                      ? "pause reviews"
                      : "chapter reviews"
                } · ${
                  currentTrial.maxSamples !== null
                    ? `${currentTrial.completedSamples} / ${currentTrial.maxSamples} samples`
                    : `${currentTrial.completedSamples} samples`
                }`}
              </p>
            </div>
            <span
              className={styles.statusPill}
              data-ready={currentTrial.active ? "true" : "false"}
            >
              {currentTrial.active
                ? "Active"
                : currentTrial.endedReason === "countReached"
                  ? "Count reached"
                  : currentTrial.endedReason === "periodEnded"
                    ? "Period ended"
                    : currentTrial.endedReason === "baselineChanged"
                      ? "Baseline changed"
                      : "Stopped"}
            </span>
          </div>

          <p className={styles.selectedMeta}>
            {`Baseline: ${currentTrial.baseline.model} (${currentTrial.baseline.promptVersion})`}
          </p>
          <p className={styles.selectedMeta}>
            {`Challenger: ${currentTrial.challenger.model} (${currentTrial.challenger.promptVersion})`}
          </p>
          <p className={styles.selectedMeta}>
            {[
              currentTrial.costEstimate.estimatedExtraSecondsPerSample !== null
                ? `Est. +${currentTrial.costEstimate.estimatedExtraSecondsPerSample.toFixed(1)} s per sample`
                : "Runs two sequential passes per sample",
              currentTrial.costEstimate.combinedMemoryGb !== null
                ? currentTrial.costEstimate.requiresSecondModelMemory
                  ? `Combined memory ~${currentTrial.costEstimate.combinedMemoryGb.toFixed(1)} GB`
                  : `Single-model memory ~${currentTrial.costEstimate.combinedMemoryGb.toFixed(1)} GB`
                : null,
            ]
              .filter(Boolean)
              .join(" · ")}
          </p>
          <p className={styles.modeDescription}>
            {currentTrial.costEstimate.batteryNote}
          </p>

          {currentTrial.active ? (
            <div className={styles.inlineActions}>
              <Button
                className={styles.applyButton}
                isDisabled={saving}
                onPress={() => void handleStopTrial()}
              >
                {saving ? "Stopping…" : "Stop trial"}
              </Button>
            </div>
          ) : null}
        </section>
      ) : null}

      <section className={styles.modeCard} aria-label="Configure A/B trial">
        <h3 className={styles.modeTitle}>Start a blind A/B trial</h3>
        <p className={styles.modeDescription}>
          {`Baseline (${TRIAL_MODE_LABELS[trialMode]}): ${activeBaselineModel} · ${activeBaselinePromptVersion}. Sampled ${
            trialMode === "conversation"
              ? "turns run both replies sequentially in randomized A/B order and keep only your chosen reply in chat history."
              : "reviews run both finding sets sequentially in randomized A/B order without overlapping underlines and activate only your chosen set."
          }`}
        </p>

        <Form
          className={styles.abForm}
          onSubmit={(event) => {
            event.preventDefault();
            void handleStartTrial();
          }}
        >
          <Select
            className={styles.select}
            selectedKey={trialMode}
            isDisabled={saving}
            onSelectionChange={(key) => {
              if (
                key === "conversation" ||
                key === "pauseReview" ||
                key === "review"
              ) {
                setTrialMode(key);
                setChallengerModel(KEEP_BASELINE_KEY);
                setChallengerPrompt(KEEP_BASELINE_KEY);
              }
            }}
          >
            <Label className={styles.fieldLabel}>Trial mode</Label>
            <Button className={styles.selectTrigger}>
              <SelectValue className={styles.selectValue}>
                {() => TRIAL_MODE_LABELS[trialMode]}
              </SelectValue>
              <ChevronDown aria-hidden size={15} className={styles.chevron} />
            </Button>
            <Popover
              className={styles.popover}
              placement="bottom start"
              offset={4}
            >
              <ListBox className={styles.listBox}>
                {PROMPT_MODES.map((m) => (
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

          <div className={styles.abFieldRow}>
            <Select
              className={styles.select}
              selectedKey={challengerModel}
              isDisabled={saving}
              onSelectionChange={(key) => {
                if (typeof key === "string") setChallengerModel(key);
              }}
            >
              <Label className={styles.fieldLabel}>Challenger model</Label>
              <Button className={styles.selectTrigger}>
                <SelectValue className={styles.selectValue}>
                  {() =>
                    challengerModel === KEEP_BASELINE_KEY
                      ? `Same as baseline (${activeBaselineModel})`
                      : challengerModel
                  }
                </SelectValue>
                <ChevronDown aria-hidden size={15} className={styles.chevron} />
              </Button>
              <Popover
                className={styles.popover}
                placement="bottom start"
                offset={4}
              >
                <ListBox className={styles.listBox}>
                  <ListBoxItem
                    id={KEEP_BASELINE_KEY}
                    textValue="Same as baseline (prompt-only trial)"
                    className={styles.listItem}
                  >
                    {({ isSelected }) => (
                      <>
                        <span>{`Same as baseline (${activeBaselineModel})`}</span>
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
                  {pulledModels.map((item) => (
                    <ListBoxItem
                      key={item.name}
                      id={item.name}
                      textValue={item.name}
                      className={styles.listItem}
                    >
                      {({ isSelected }) => (
                        <>
                          <span>{item.name}</span>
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

            <Select
              className={styles.select}
              selectedKey={challengerPrompt}
              isDisabled={saving}
              onSelectionChange={(key) => {
                if (typeof key === "string") setChallengerPrompt(key);
              }}
            >
              <Label className={styles.fieldLabel}>Challenger prompt</Label>
              <Button className={styles.selectTrigger}>
                <SelectValue className={styles.selectValue}>
                  {() =>
                    challengerPrompt === KEEP_BASELINE_KEY
                      ? `Same as baseline (${activeBaselinePromptName})`
                      : challengerPrompt
                  }
                </SelectValue>
                <ChevronDown aria-hidden size={15} className={styles.chevron} />
              </Button>
              <Popover
                className={styles.popover}
                placement="bottom start"
                offset={4}
              >
                <ListBox className={styles.listBox}>
                  <ListBoxItem
                    id={KEEP_BASELINE_KEY}
                    textValue="Same as baseline (model-only trial)"
                    className={styles.listItem}
                  >
                    {({ isSelected }) => (
                      <>
                        <span>{`Same as baseline (${activeBaselinePromptName})`}</span>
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
                  {modePrompts.map((item) => (
                    <ListBoxItem
                      key={item.name}
                      id={item.name}
                      textValue={item.version}
                      className={styles.listItem}
                    >
                      {({ isSelected }) => (
                        <>
                          <span>{item.version}</span>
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
          </div>

          <div className={styles.abNumberRow}>
            <TextField
              className={styles.abNumberField}
              value={samplingPercent}
              onChange={setSamplingPercent}
              isDisabled={saving}
            >
              <Label className={styles.fieldLabel}>Sampling share (%)</Label>
              <Input
                className={styles.customInput}
                inputMode="numeric"
                autoComplete="off"
              />
            </TextField>

            <TextField
              className={styles.abNumberField}
              value={maxSamples}
              onChange={setMaxSamples}
              isDisabled={saving}
            >
              <Label className={styles.fieldLabel}>Max samples (1–50)</Label>
              <Input
                className={styles.customInput}
                inputMode="numeric"
                autoComplete="off"
              />
            </TextField>

            <TextField
              className={styles.abNumberField}
              value={durationHours}
              onChange={setDurationHours}
              isDisabled={saving}
            >
              <Label className={styles.fieldLabel}>Period hours (opt.)</Label>
              <Input
                className={styles.customInput}
                inputMode="numeric"
                placeholder="e.g. 24"
                autoComplete="off"
              />
            </TextField>
          </div>

          <div className={styles.inlineActions}>
            <Button
              type="submit"
              className={styles.applyButton}
              isDisabled={saving}
            >
              {saving ? "Starting…" : "Start A/B trial"}
            </Button>
          </div>
        </Form>
      </section>
    </div>
  );
}

export function StatisticsTabPanel({
  active,
  onAnnounce,
  onAdopted,
}: {
  active: boolean;
  onAnnounce: (msg: string) => void;
  onAdopted?: () => void;
}) {
  const queryClient = useQueryClient();
  const statsQuery = useQuery({
    ...pairWriterAbStatsQueryOptions,
    enabled: active,
  });
  const [adoptingKey, setAdoptingKey] = useState<string | null>(null);
  const [exporting, setExporting] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);

  const data = statsQuery.data ?? null;

  async function handleAdopt(variant: {
    mode: AbTrialMode;
    model: string;
    promptName: string;
    promptVersion: string;
  }) {
    const key = `${variant.mode}:${variant.model}:${variant.promptVersion}`;
    setAdoptingKey(key);
    setErrorMessage(null);
    setStatusMessage(null);
    const cachedModels = queryClient.getQueryData<PairWriterModelsResponse>(
      pairWriterModelsQueryOptions.queryKey,
    );
    const previousModel = cachedModels?.settings[variant.mode].model ?? null;
    const modelBody =
      variant.mode === "conversation"
        ? { conversation: variant.model }
        : variant.mode === "pauseReview"
          ? { pauseReview: variant.model }
          : { review: variant.model };
    const promptBody: ReplacePairWriterPromptsRequest =
      variant.mode === "conversation"
        ? { conversation: variant.promptName }
        : variant.mode === "pauseReview"
          ? { pauseReview: variant.promptName }
          : { review: variant.promptName };
    try {
      const updatedModels = await replacePairWriterModels(modelBody);
      queryClient.setQueryData(
        pairWriterModelsQueryOptions.queryKey,
        updatedModels,
      );
      try {
        const updatedPrompts = await replacePairWriterPrompts(promptBody);
        queryClient.setQueryData(
          pairWriterPromptsQueryOptions.queryKey,
          updatedPrompts,
        );
      } catch (promptError) {
        if (previousModel !== null && previousModel !== variant.model) {
          const revertBody =
            variant.mode === "conversation"
              ? { conversation: previousModel }
              : variant.mode === "pauseReview"
                ? { pauseReview: previousModel }
                : { review: previousModel };
          try {
            const revertedModels = await replacePairWriterModels(revertBody);
            queryClient.setQueryData(
              pairWriterModelsQueryOptions.queryKey,
              revertedModels,
            );
          } catch {
            void queryClient.invalidateQueries({
              queryKey: pairWriterModelsQueryOptions.queryKey,
            });
          }
        }
        throw promptError;
      }
      void queryClient.invalidateQueries({
        queryKey: pairWriterAbTrialQueryOptions.queryKey,
      });
      const modeLabel = TRIAL_MODE_LABELS[variant.mode];
      const msg = `Adopted ${variant.model} with ${variant.promptName} for ${modeLabel}.`;
      setStatusMessage(msg);
      onAnnounce(msg);
      onAdopted?.();
    } catch (error) {
      setErrorMessage(
        describeProblem(error, "Could not adopt the selected variant."),
      );
    } finally {
      setAdoptingKey(null);
    }
  }

  async function handleExport() {
    setExporting(true);
    setErrorMessage(null);
    setStatusMessage(null);
    try {
      const exported = await exportPairWriterAbStats();
      const json = `${JSON.stringify(exported, null, 2)}\n`;
      const blob = new Blob([json], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = "writer-ab-stats.json";
      anchor.click();
      URL.revokeObjectURL(url);
      const msg = "Exported zero-prose A/B statistics JSON for evals report.";
      setStatusMessage(msg);
      onAnnounce(msg);
    } catch (error) {
      setErrorMessage(
        describeProblem(error, "Could not export A/B statistics."),
      );
    } finally {
      setExporting(false);
    }
  }

  if (statsQuery.isPending && !data) {
    return <p className={styles.loadingText}>Loading A/B statistics…</p>;
  }
  if (statsQuery.isError) {
    return (
      <div className={styles.alertBanner} role="alert">
        <AlertTriangle aria-hidden size={16} className={styles.alertIcon} />
        <p className={styles.bannerText}>
          Could not load A/B statistics from the Writer service.
        </p>
      </div>
    );
  }
  if (!data) return null;

  return (
    <div className={styles.tabSection}>
      <div className={styles.statsHeaderRow}>
        <p className={styles.modeDescription}>
          Zero-prose counts, win rates, and latencies only. Never stores
          manuscript, prompt-body, or message text.
        </p>
        <Button
          className={styles.refreshButton}
          isDisabled={exporting}
          onPress={() => void handleExport()}
        >
          <Download aria-hidden size={14} />
          <span>{exporting ? "Exporting…" : "Export JSON"}</span>
        </Button>
      </div>

      {errorMessage ? (
        <div className={styles.alertBanner} role="alert">
          <AlertTriangle aria-hidden size={16} className={styles.alertIcon} />
          <p className={styles.bannerText}>{errorMessage}</p>
        </div>
      ) : null}

      {statusMessage ? (
        <output className={styles.warningBanner}>
          <p className={styles.bannerText}>{statusMessage}</p>
        </output>
      ) : null}

      {data.totalSamples === 0 &&
      data.findingOutcomes.length === 0 &&
      data.suggestionOutcomes.length === 0 ? (
        <p className={styles.loadingText}>
          No A/B samples or implicit outcomes recorded yet. Start an opt-in A/B
          trial or write with background reviews and Chat to build statistics.
        </p>
      ) : (
        <>
          {data.variants.length > 0 ? (
            <section
              className={styles.modeCard}
              aria-label="Per-variant statistics"
            >
              <h3 className={styles.modeTitle}>By model and prompt</h3>
              <div className={styles.tableWrap}>
                <table className={styles.statsTable}>
                  <thead>
                    <tr>
                      <th>Mode</th>
                      <th>Model</th>
                      <th>Prompt</th>
                      <th>W / L / T</th>
                      <th>Win rate</th>
                      <th>Samples</th>
                      <th>TTFT</th>
                      <th>Total</th>
                      <th>Action</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.variants.map((v) => {
                      const key = `${v.mode}:${v.model}:${v.promptVersion}`;
                      return (
                        <tr key={key}>
                          <td>{TRIAL_MODE_LABELS[v.mode]}</td>
                          <td>{v.model}</td>
                          <td>{v.promptVersion}</td>
                          <td>{`${v.wins} / ${v.losses} / ${v.ties}`}</td>
                          <td>{formatWinRate(v.winRate)}</td>
                          <td>{v.samples}</td>
                          <td>{formatMs(v.meanFirstTokenMs)}</td>
                          <td>{formatMs(v.meanTotalMs)}</td>
                          <td>
                            <Button
                              className={styles.adoptButton}
                              isDisabled={adoptingKey !== null}
                              onPress={() => void handleAdopt(v)}
                            >
                              {adoptingKey === key ? "Adopting…" : "Adopt"}
                            </Button>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </section>
          ) : null}

          {data.matchups.length > 0 ? (
            <section
              className={styles.modeCard}
              aria-label="Head-to-head matchups"
            >
              <h3 className={styles.modeTitle}>Head-to-head matchups</h3>
              <div className={styles.tableWrap}>
                <table className={styles.statsTable}>
                  <thead>
                    <tr>
                      <th>Mode</th>
                      <th>Baseline</th>
                      <th>Challenger</th>
                      <th>Base / Chal / Tie</th>
                      <th>Base latency</th>
                      <th>Chal latency</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.matchups.map((m, idx) => (
                      <tr key={idx}>
                        <td>{`${TRIAL_MODE_LABELS[m.mode]} (${m.varies})`}</td>
                        <td>{`${m.baseline.model} (${m.baseline.promptName})`}</td>
                        <td>{`${m.challenger.model} (${m.challenger.promptName})`}</td>
                        <td>{`${m.baselineWins} / ${m.challengerWins} / ${m.ties} (${m.samples})`}</td>
                        <td>
                          {formatLatencyPair(
                            m.baselineMeanFirstTokenMs,
                            m.baselineMeanTotalMs,
                          )}
                        </td>
                        <td>
                          {formatLatencyPair(
                            m.challengerMeanFirstTokenMs,
                            m.challengerMeanTotalMs,
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </section>
          ) : null}

          {data.findingOutcomes.length > 0 ? (
            <section
              className={styles.modeCard}
              aria-label="Implicit finding outcomes"
            >
              <h3 className={styles.modeTitle}>
                Background finding outcomes (acted vs dismissed)
              </h3>
              <div className={styles.tableWrap}>
                <table className={styles.statsTable}>
                  <thead>
                    <tr>
                      <th>Mode</th>
                      <th>Agent</th>
                      <th>Model</th>
                      <th>Prompt</th>
                      <th>Acted / Dismissed</th>
                      <th>Act rate</th>
                      <th>Dismiss rate</th>
                      <th>Action</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.findingOutcomes.map((f) => {
                      const key = `${f.mode}:${f.model}:${f.promptVersion}`;
                      return (
                        <tr key={`${key}:${f.agent}`}>
                          <td>{TRIAL_MODE_LABELS[f.mode]}</td>
                          <td>{f.agentLabel}</td>
                          <td>{f.model}</td>
                          <td>{f.promptVersion}</td>
                          <td>{`${f.acted} / ${f.dismissed}`}</td>
                          <td>{formatWinRate(f.actRate)}</td>
                          <td>{formatWinRate(f.dismissRate)}</td>
                          <td>
                            <Button
                              className={styles.adoptButton}
                              isDisabled={adoptingKey !== null}
                              onPress={() => void handleAdopt(f)}
                            >
                              {adoptingKey === key ? "Adopting…" : "Adopt"}
                            </Button>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </section>
          ) : null}

          {data.suggestionOutcomes.length > 0 ? (
            <section
              className={styles.modeCard}
              aria-label="Implicit suggestion outcomes"
            >
              <h3 className={styles.modeTitle}>
                Conversation suggestion outcomes (kept, edited, discarded)
              </h3>
              <div className={styles.tableWrap}>
                <table className={styles.statsTable}>
                  <thead>
                    <tr>
                      <th>Model</th>
                      <th>Prompt</th>
                      <th>Kept / Edited / Discarded</th>
                      <th>Kept</th>
                      <th>Edited</th>
                      <th>Discarded</th>
                      <th>Action</th>
                    </tr>
                  </thead>
                  <tbody>
                    {data.suggestionOutcomes.map((s) => {
                      const key = `${s.mode}:${s.model}:${s.promptVersion}`;
                      return (
                        <tr key={key}>
                          <td>{s.model}</td>
                          <td>{s.promptVersion}</td>
                          <td>{`${s.kept} / ${s.edited} / ${s.discarded}`}</td>
                          <td>{formatWinRate(s.keptRate)}</td>
                          <td>{formatWinRate(s.editedRate)}</td>
                          <td>{formatWinRate(s.discardedRate)}</td>
                          <td>
                            <Button
                              className={styles.adoptButton}
                              isDisabled={adoptingKey !== null}
                              onPress={() => void handleAdopt(s)}
                            >
                              {adoptingKey === key ? "Adopting…" : "Adopt"}
                            </Button>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </section>
          ) : null}
        </>
      )}
    </div>
  );
}
