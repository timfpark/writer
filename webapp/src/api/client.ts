import createClient from "openapi-fetch";
import type { components, paths } from "./generated/schema";

export type Health = components["schemas"]["Health"];
export type Problem = components["schemas"]["Problem"];
export type ProblemCode = components["schemas"]["ProblemCode"];
export type Workspace = components["schemas"]["Workspace"];
export type WorkspaceItem = components["schemas"]["WorkspaceItem"];
export type ItemKind = components["schemas"]["ItemKind"];
export type Folder = components["schemas"]["Folder"];
export type Document = components["schemas"]["Document"];
export type DocumentContent = components["schemas"]["DocumentContent"];
export type SnapshotError = components["schemas"]["SnapshotError"];
export type CommitKind = components["schemas"]["CommitKind"];
export type CommitDelta = components["schemas"]["CommitDelta"];
export type Commit = components["schemas"]["Commit"];
export type CommitList = components["schemas"]["CommitList"];
export type CommitTree = components["schemas"]["CommitTree"];
export type CommitDocument = components["schemas"]["CommitDocument"];
export type CreateCommitRequest = components["schemas"]["CreateCommitRequest"];
export type CreateCommitRestoreRequest =
  components["schemas"]["CreateCommitRestoreRequest"];
export type CommitRestoreResult = components["schemas"]["CommitRestoreResult"];
export type ProgressGroupBy = components["schemas"]["ProgressGroupBy"];
export type ProgressTotals = components["schemas"]["ProgressTotals"];
export type ProgressBucket = components["schemas"]["ProgressBucket"];
export type ItemStats = components["schemas"]["ItemStats"];
export type ProgressReport = components["schemas"]["ProgressReport"];
export type DailyActivity = components["schemas"]["DailyActivity"];
export type CreateActivityRecordRequest =
  components["schemas"]["CreateActivityRecordRequest"];
export type ActivityRecordResult =
  components["schemas"]["ActivityRecordResult"];
export type PairWriterStatus = components["schemas"]["PairWriterStatus"];
export type PairWriterIssue = components["schemas"]["PairWriterIssue"];
export type ModelLocality = components["schemas"]["ModelLocality"];
export type CloudModelTier = components["schemas"]["CloudModelTier"];
export type CloudPricingInfo = components["schemas"]["CloudPricingInfo"];
export type RuntimeStatus = components["schemas"]["RuntimeStatus"];
export type RuntimeReadiness = components["schemas"]["RuntimeReadiness"];
export type PairWriterRuntimes = components["schemas"]["PairWriterRuntimes"];
export type CloudConsentDisclosure =
  components["schemas"]["CloudConsentDisclosure"];
export type PairWriterCloudConsentResponse =
  components["schemas"]["PairWriterCloudConsentResponse"];
export type ReplacePairWriterCloudConsentRequest =
  components["schemas"]["ReplacePairWriterCloudConsentRequest"];
export type CloudConsentChangedEvent =
  components["schemas"]["CloudConsentChangedEvent"];
export type ChatSelectionInput = components["schemas"]["ChatSelectionInput"];
export type ChatContextDocument = components["schemas"]["ChatContextDocument"];
export type ChatReplyDelta = components["schemas"]["ChatReplyDelta"];
export type ChatReplyMetrics = components["schemas"]["ChatReplyMetrics"];
export type ChatReadSource = components["schemas"]["ChatReadSource"];
export type ChatSourceKind = components["schemas"]["ChatSourceKind"];
export type ReadingScope = components["schemas"]["ReadingScope"];
export type Thread = components["schemas"]["Thread"];
export type ThreadList = components["schemas"]["ThreadList"];
export type CreateThreadRequest = components["schemas"]["CreateThreadRequest"];
export type ApiPinnedFinding = components["schemas"]["PinnedFinding"];
export type PinnedFindingInput = components["schemas"]["PinnedFindingInput"];
export type PinnedPassage = components["schemas"]["PinnedPassage"];
export type PinnedPassageInput = components["schemas"]["PinnedPassageInput"];
export type Turn = components["schemas"]["Turn"];
export type TurnList = components["schemas"]["TurnList"];
export type TurnStatus = components["schemas"]["TurnStatus"];
export type TurnInitiator = components["schemas"]["TurnInitiator"];
export type TurnSelection = components["schemas"]["TurnSelection"];
export type TurnAddedDocument = components["schemas"]["TurnAddedDocument"];
export type CreateThreadTurnRequest =
  components["schemas"]["CreateThreadTurnRequest"];
export type TurnDocumentInput = components["schemas"]["TurnDocumentInput"];
export type TurnStartedEvent = components["schemas"]["TurnStartedEvent"];
export type TurnDoneEvent = components["schemas"]["TurnDoneEvent"];
export type WhatItRead = components["schemas"]["WhatItRead"];
export type ReadSource = components["schemas"]["ReadSource"];
export type ReadSourceKind = components["schemas"]["ReadSourceKind"];
export type TriggerKind = components["schemas"]["TriggerKind"];
export type ReplaceThreadReadRequest =
  components["schemas"]["ReplaceThreadReadRequest"];
export type ThreadAudit = components["schemas"]["ThreadAudit"];
export type TurnAudit = components["schemas"]["TurnAudit"];
export type AuditRecord = components["schemas"]["AuditRecord"];
export type AuditOutcome = components["schemas"]["AuditOutcome"];
export type ThreadExport = components["schemas"]["ThreadExport"];
export type ThreadExportFormat = components["schemas"]["ThreadExportFormat"];
export type TextSnapshot = components["schemas"]["TextSnapshot"];
export type BackgroundAgent = components["schemas"]["BackgroundAgent"];
export type BlockKind = components["schemas"]["BlockKind"];
export type PersistedFindingCategory =
  components["schemas"]["PersistedFindingCategory"];
export type DocumentReviewPassage =
  components["schemas"]["DocumentReviewPassage"];
export type CreateDocumentReviewRequest =
  components["schemas"]["CreateDocumentReviewRequest"];
export type FindingPassage = components["schemas"]["FindingPassage"];
export type Finding = components["schemas"]["Finding"];
export type LiveFindingAnchor = components["schemas"]["LiveFindingAnchor"];
export type ReviewFindingEvent = components["schemas"]["ReviewFindingEvent"];
export type ReviewDoneStatus = components["schemas"]["ReviewDoneStatus"];
export type ReviewDoneEvent = components["schemas"]["ReviewDoneEvent"];
export type ReaderReaction = components["schemas"]["ReaderReaction"];
export type DocumentFindings = components["schemas"]["DocumentFindings"];
export type Dismissal = components["schemas"]["Dismissal"];
export type DismissalList = components["schemas"]["DismissalList"];
export type CreateDocumentDismissalRequest =
  components["schemas"]["CreateDocumentDismissalRequest"];
export type ReplacePairWriterPauseRequest =
  components["schemas"]["ReplacePairWriterPauseRequest"];
export type PairWriterPauseStatus =
  components["schemas"]["PairWriterPauseStatus"];
export type PowerSource = components["schemas"]["PowerSource"];
export type PowerPolicy = components["schemas"]["PowerPolicy"];
export type PowerPolicyStatus = components["schemas"]["PowerPolicyStatus"];
export type ModeReadiness = components["schemas"]["ModeReadiness"];
export type PairWriterModes = components["schemas"]["PairWriterModes"];
export type FindingsUpdatedEvent =
  components["schemas"]["FindingsUpdatedEvent"];
export type ReviewAbReadyEvent = components["schemas"]["ReviewAbReadyEvent"];
export type BlindReviewPassage = components["schemas"]["BlindReviewPassage"];
export type BlindReviewFinding = components["schemas"]["BlindReviewFinding"];
export type PendingReviewAbComparison =
  components["schemas"]["PendingReviewAbComparison"];
export type PendingReviewAbComparisonResponse =
  components["schemas"]["PendingReviewAbComparisonResponse"];
export type ReplaceDocumentReviewAbChoiceRequest =
  components["schemas"]["ReplaceDocumentReviewAbChoiceRequest"];
export type DocumentReviewAbChoiceResponse =
  components["schemas"]["DocumentReviewAbChoiceResponse"];
export type FindingImplicitOutcome =
  components["schemas"]["FindingImplicitOutcome"];
export type SuggestionOutcome = components["schemas"]["SuggestionOutcome"];
export type FindingOutcomeStatsView =
  components["schemas"]["FindingOutcomeStatsView"];
export type SuggestionOutcomeStatsView =
  components["schemas"]["SuggestionOutcomeStatsView"];
export type ReplaceFindingOutcomeRequest =
  components["schemas"]["ReplaceFindingOutcomeRequest"];
export type ReplaceThreadTurnSuggestionOutcomeRequest =
  components["schemas"]["ReplaceThreadTurnSuggestionOutcomeRequest"];
export type ArtifactsUpdatedEvent =
  components["schemas"]["ArtifactsUpdatedEvent"];
export type PauseChangedEvent = components["schemas"]["PauseChangedEvent"];
export type PowerChangedEvent = components["schemas"]["PowerChangedEvent"];
export type ThreadActivityEvent = components["schemas"]["ThreadActivityEvent"];
export type ModelsChangedEvent = components["schemas"]["ModelsChangedEvent"];
export type ArtifactKind = components["schemas"]["ArtifactKind"];
export type ArtifactProvenance = components["schemas"]["ArtifactProvenance"];
export type OpenThreadStatus = components["schemas"]["OpenThreadStatus"];
export type ArtifactCitation = components["schemas"]["ArtifactCitation"];
export type ArtifactEntry = components["schemas"]["ArtifactEntry"];
export type ArtifactList = components["schemas"]["ArtifactList"];
export type ReplaceArtifactOverrideRequest =
  components["schemas"]["ReplaceArtifactOverrideRequest"];
export type DocumentSettlement = components["schemas"]["DocumentSettlement"];
export type MeasuredModelInfo = components["schemas"]["MeasuredModelInfo"];
export type AvailableModel = components["schemas"]["AvailableModel"];
export type ModeModelSetting = components["schemas"]["ModeModelSetting"];
export type PairWriterModelSettings =
  components["schemas"]["PairWriterModelSettings"];
export type PairWriterModelsResponse =
  components["schemas"]["PairWriterModelsResponse"];
export type ReplacePairWriterModelsRequest =
  components["schemas"]["ReplacePairWriterModelsRequest"];
export type PromptMode = components["schemas"]["PromptMode"];
export type PromptSource = components["schemas"]["PromptSource"];
export type AvailablePrompt = components["schemas"]["AvailablePrompt"];
export type ModePromptSetting = components["schemas"]["ModePromptSetting"];
export type PairWriterPromptSettings =
  components["schemas"]["PairWriterPromptSettings"];
export type PairWriterPromptsResponse =
  components["schemas"]["PairWriterPromptsResponse"];
export type ReplacePairWriterPromptsRequest =
  components["schemas"]["ReplacePairWriterPromptsRequest"];
export type PromptsChangedEvent = components["schemas"]["PromptsChangedEvent"];
export type AbTrialChangedEvent = components["schemas"]["AbTrialChangedEvent"];
export type AbTrialMode = components["schemas"]["AbTrialMode"];
export type AbTrialVariation = components["schemas"]["AbTrialVariation"];
export type AbTrialEndedReason = components["schemas"]["AbTrialEndedReason"];
export type AbVariantInfo = components["schemas"]["AbVariantInfo"];
export type AbTrialCostEstimate = components["schemas"]["AbTrialCostEstimate"];
export type AbTrial = components["schemas"]["AbTrial"];
export type PairWriterAbTrialResponse =
  components["schemas"]["PairWriterAbTrialResponse"];
export type ReplacePairWriterAbTrialRequest =
  components["schemas"]["ReplacePairWriterAbTrialRequest"];
export type AbVariantStatsView = components["schemas"]["AbVariantStatsView"];
export type AbMatchupStatsView = components["schemas"]["AbMatchupStatsView"];
export type PairWriterAbStatsResponse =
  components["schemas"]["PairWriterAbStatsResponse"];
export type AbStatsExportKind = components["schemas"]["AbStatsExportKind"];
export type AbStatsExport = components["schemas"]["AbStatsExport"];
export type AbSlot = components["schemas"]["AbSlot"];
export type AbChoice = components["schemas"]["AbChoice"];
export type AbOutcome = components["schemas"]["AbOutcome"];
export type AbTurnDeltaEvent = components["schemas"]["AbTurnDeltaEvent"];
export type PendingAbComparison = components["schemas"]["PendingAbComparison"];
export type PendingAbComparisonResponse =
  components["schemas"]["PendingAbComparisonResponse"];
export type ReplaceThreadTurnChoiceRequest =
  components["schemas"]["ReplaceThreadTurnChoiceRequest"];
export type ThreadTurnChoiceResponse =
  components["schemas"]["ThreadTurnChoiceResponse"];

// The only way components reach the service. Paths are same-origin, so the
// development server's /api/ proxy, or any host that routes /api/ to the
// service, serves them. fetch is looked up on every call, rather than captured
// when the client is created, so tests can replace it.
export const client = createClient<paths>({
  baseUrl: globalThis.location.origin,
  fetch: (request) => globalThis.fetch(request),
});
