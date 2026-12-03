import createClient from "openapi-fetch";
import type { components, paths } from "./generated/schema";

export type Health = components["schemas"]["Health"];
export type Problem = components["schemas"]["Problem"];
export type WorkspaceItem = components["schemas"]["WorkspaceItem"];
export type ItemKind = components["schemas"]["ItemKind"];
export type Folder = components["schemas"]["Folder"];
export type Document = components["schemas"]["Document"];
export type DocumentContent = components["schemas"]["DocumentContent"];
export type PairWriterStatus = components["schemas"]["PairWriterStatus"];
export type PairWriterIssue = components["schemas"]["PairWriterIssue"];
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
export type CreatePairWriterReviewRequest =
  components["schemas"]["CreatePairWriterReviewRequest"];
export type ReviewPassageInput = components["schemas"]["ReviewPassageInput"];
export type PairWriterReviewResponse =
  components["schemas"]["PairWriterReviewResponse"];
export type ReviewFinding = components["schemas"]["ReviewFinding"];
export type ReviewAgentKind = components["schemas"]["ReviewAgentKind"];
export type FindingCategory = components["schemas"]["FindingCategory"];
export type FindingAnchor = components["schemas"]["FindingAnchor"];
export type FindingAudit = components["schemas"]["FindingAudit"];

// The only way components reach the service. Paths are same-origin, so the
// development server's /api/ proxy, or any host that routes /api/ to the
// service, serves them. fetch is looked up on every call, rather than captured
// when the client is created, so tests can replace it.
export const client = createClient<paths>({
  baseUrl: globalThis.location.origin,
  fetch: (request) => globalThis.fetch(request),
});
