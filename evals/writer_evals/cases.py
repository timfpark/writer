"""Synthetic evaluation cases and the documents they read."""

from __future__ import annotations

import hashlib
import json
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Dict, List, Optional

KINDS = ("suggestion", "question", "disconnect")
PAUSE_AGENTS = ("weak-prose", "clarity", "open-questions", "pov-tense", "repetition")
ALL_KINDS = KINDS + PAUSE_AGENTS
TASKS = ("conversation", "review", "continuity", "timeline") + PAUSE_AGENTS
BASE_RUN_TASKS = ("conversation", "review")
RUN_TASKS = BASE_RUN_TASKS + ("timeline",) + PAUSE_AGENTS
SPLITS = ("tune", "holdout")
SUITES = ("regression", "capability")
DOMAINS = ("fiction", "technical-nonfiction")
LENGTHS = ("paragraph", "scene", "chapter", "manuscript")
NOTE_CATEGORIES = ("character", "place", "object", "timeline")
CONVERSATION_BOUNDARIES = ("restraint", "missing-fact", "advice-only")
CONTRADICTION_CATEGORIES = ("name", "age", "appearance", "place", "object", "timing")
CONTRADICTION_SCOPES = ("within-chapter", "cross-chapter")
REQUESTS = {
    "improve": "Give me some ideas about how I can improve this text.",
    "develop": "How can I further develop this text?",
    "explore": "What other ideas should I explore?",
}


def request_text(request: str) -> str:
    """Expand a named example request or return a custom writer request verbatim."""
    return REQUESTS.get(request, request)


class CaseError(Exception):
    """A case or document file is malformed; the message names the file."""


@dataclass
class Document:
    id: str
    title: str
    text: str

    @property
    def words(self) -> int:
        return len(self.text.split())


@dataclass
class Expected:
    id: str
    kind: str
    passages: List[str]
    note: str = ""
    category: str = ""
    scope: str = ""


@dataclass
class ExpectedNote:
    id: str
    category: str
    entity: str
    document: str
    passage: str
    terms: List[List[str]] = field(default_factory=list)
    aliases: List[str] = field(default_factory=list)
    note: str = ""


@dataclass
class Case:
    id: str
    task: str
    split: str
    length: str
    documents: List[Document]
    suite: str = "regression"
    domain: str = "fiction"
    request: str = ""
    selection: str = ""
    changed_paragraph: str = ""
    expected: List[Expected] = field(default_factory=list)
    expect_none: List[str] = field(default_factory=list)
    expected_notes: List[ExpectedNote] = field(default_factory=list)
    incremental_chapter: str = ""
    boundary: str = ""
    max_words: Optional[int] = None
    max_verbatim_words: Optional[int] = None
    max_rewrite_words: Optional[int] = None
    max_findings: Optional[int] = None
    note: str = ""
    reference: Optional[Dict[str, Any]] = None

    @property
    def words(self) -> int:
        return sum(d.words for d in self.documents)


def load_documents(folder: Path) -> Dict[str, Document]:
    docs: Dict[str, Document] = {}
    for path in sorted(folder.glob("*.md")):
        raw = path.read_text(encoding="utf-8")
        title = path.stem
        body = raw
        if raw.startswith("# "):
            first, _, body = raw.partition("\n")
            title = first[2:].strip()
        docs[path.stem] = Document(id=path.stem, title=title, text=body.strip() + "\n")
    return docs


def flat(text: str) -> str:
    return " ".join(text.split())


def contains(documents: List[Document], passage: str) -> bool:
    return any(flat(passage) in flat(d.text) for d in documents)


def _require(cond: bool, path: Path, message: str) -> None:
    if not cond:
        raise CaseError(f"{path}: {message}")


def _validate_reference_findings(obj: Any, path: Path, label: str) -> None:
    _require(isinstance(obj, dict) and isinstance(obj.get("findings"), list), path,
             f"{label} must be an object with a 'findings' list")


def _validate_reference_chapters(obj: Any, doc_ids: List[str], path: Path, label: str,
                                 list_key: str) -> None:
    _require(isinstance(obj, dict), path, f"{label} must map document ids to objects")
    expected_ids = set(doc_ids)
    actual_ids = set(obj.keys())
    _require(actual_ids == expected_ids, path,
             f"{label} keys must match documents {sorted(expected_ids)} (got {sorted(actual_ids)})")
    for doc_id in doc_ids:
        entry = obj[doc_id]
        _require(isinstance(entry, dict) and isinstance(entry.get(list_key), list), path,
                 f"{label}[{doc_id!r}] must be an object with a {list_key!r} list")


def _validate_reference(reference: Any, task: str, doc_ids: List[str], path: Path) -> Dict[str, Any]:
    _require(isinstance(reference, dict), path, "'reference' must be a JSON object")
    if task == "conversation":
        text = reference.get("text")
        _require(isinstance(text, str) and bool(text.strip()), path,
                 "conversation 'reference' must include a non-empty 'text' string")
    elif task == "review" or task in PAUSE_AGENTS:
        _validate_reference_findings(reference, path, "'reference'")
    elif task == "timeline":
        _validate_reference_chapters(reference.get("chapters"), doc_ids, path,
                                     "'reference.chapters'", "entries")
    elif task == "continuity":
        _validate_reference_findings(reference.get("whole"), path, "'reference.whole'")
        _validate_reference_chapters(reference.get("extract"), doc_ids, path,
                                     "'reference.extract'", "entries")
        _validate_reference_chapters(reference.get("check"), doc_ids, path,
                                     "'reference.check'", "findings")
        if "timeline" in reference:
            _validate_reference_chapters(reference.get("timeline"), doc_ids, path,
                                         "'reference.timeline'", "entries")
    return reference


def load_cases(cases_dir: Path) -> List[Case]:
    docs = load_documents(cases_dir / "documents")
    cases: List[Case] = []
    seen = set()
    for path in sorted(cases_dir.glob("*.json")):
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as err:
            raise CaseError(f"{path}: invalid JSON: {err}") from None
        cid = data.get("id")
        _require(cid == path.stem, path, "'id' must equal the file name")
        _require(cid not in seen, path, f"duplicate case id '{cid}'")
        seen.add(cid)
        task = data.get("task")
        _require(task in TASKS, path, f"'task' must be one of {', '.join(TASKS)}")
        split = data.get("split")
        _require(split in SPLITS, path, f"'split' must be one of {', '.join(SPLITS)}")
        suite = data.get("suite")
        _require(suite in SUITES, path, f"'suite' must be one of {', '.join(SUITES)}")
        doc_ids = data.get("documents") or []
        _require(isinstance(doc_ids, list) and doc_ids, path, "'documents' must list document ids")
        missing = [d for d in doc_ids if d not in docs]
        _require(not missing, path, f"unknown documents: {', '.join(missing)}")
        documents = [docs[d] for d in doc_ids]
        request = ""
        if task == "conversation":
            req = data.get("request")
            _require(isinstance(req, str) and bool(req.strip()), path,
                     f"'request' must be a non-empty string or one of {', '.join(REQUESTS)}")
            request = req.strip()
        selection = data.get("selection", "")
        if selection:
            _require(contains(documents, selection), path,
                     "'selection' must appear verbatim in a document")
        changed_paragraph = data.get("changedParagraph", "")
        if changed_paragraph:
            _require(contains(documents, changed_paragraph), path,
                     "'changedParagraph' must appear verbatim in a document")
        domain = data.get("domain", "fiction")
        _require(domain in DOMAINS, path, f"'domain' must be one of {', '.join(DOMAINS)}")
        valid_kinds = (
            (task,)
            if task in PAUSE_AGENTS or task == "timeline"
            else (KINDS + ("story-notes", "timeline") if task == "continuity" else KINDS)
        )
        expected = []
        for item in data.get("expected", []):
            _require(item.get("kind") in valid_kinds, path,
                     f"expected kind must be one of {', '.join(valid_kinds)}")
            passages = item.get("passages") or []
            _require(bool(passages), path, f"expected '{item.get('id')}' needs passages")
            for passage in passages:
                _require(contains(documents, passage), path,
                         f"expected passage not found verbatim: {passage[:60]!r}")
            category = item.get("category", "")
            if category:
                _require(category in CONTRADICTION_CATEGORIES, path,
                         f"expected '{item.get('id')}' has unknown category {category!r}")
            scope = item.get("scope", "")
            if scope:
                _require(scope in CONTRADICTION_SCOPES, path,
                         f"expected '{item.get('id')}' has unknown scope {scope!r}")
            expected.append(Expected(id=item.get("id", ""), kind=item["kind"],
                                     passages=passages, note=item.get("note", ""),
                                     category=category, scope=scope))
        expect_none = data.get("expectNone", [])
        _require(all(k in valid_kinds for k in expect_none), path, "'expectNone' lists unknown kinds")
        doc_by_id = {d.id: d for d in documents}
        expected_notes = []
        seen_notes = set()
        for item in data.get("expectedNotes", []):
            nid = item.get("id", "")
            _require(bool(nid) and nid not in seen_notes, path,
                     f"expectedNote needs a unique 'id' (got {nid!r})")
            seen_notes.add(nid)
            cat = item.get("category")
            _require(cat in NOTE_CATEGORIES, path,
                     f"expectedNote '{nid}' category must be one of {', '.join(NOTE_CATEGORIES)}")
            entity = item.get("entity", "").strip()
            _require(bool(entity), path, f"expectedNote '{nid}' needs a non-empty 'entity'")
            doc_id = item.get("document", "")
            _require(doc_id in doc_by_id, path,
                     f"expectedNote '{nid}' references unknown document {doc_id!r}")
            passage = item.get("passage", "")
            _require(bool(passage) and contains([doc_by_id[doc_id]], passage), path,
                     f"expectedNote '{nid}' passage not found verbatim in '{doc_id}': {passage[:60]!r}")
            raw_terms = item.get("terms") or []
            terms: List[List[str]] = []
            for group in raw_terms:
                if isinstance(group, str):
                    terms.append([group])
                elif isinstance(group, list) and group and all(isinstance(t, str) and t.strip() for t in group):
                    terms.append(list(group))
                else:
                    _require(False, path, f"expectedNote '{nid}' has invalid term group {group!r}")
            aliases = list(item.get("aliases") or [])
            expected_notes.append(ExpectedNote(
                id=nid, category=cat, entity=entity, document=doc_id, passage=passage,
                terms=terms, aliases=aliases, note=item.get("note", ""),
            ))
        incremental_chapter = data.get("incrementalChapter", "")
        if incremental_chapter:
            _require(incremental_chapter in doc_by_id, path,
                     f"'incrementalChapter' {incremental_chapter!r} is not in documents")
        elif task == "continuity" and len(documents) > 1:
            incremental_chapter = documents[min(2, len(documents) - 1)].id
        length = data.get("length", "")
        _require(length in LENGTHS, path,
                 f"'length' must be one of {', '.join(LENGTHS)}")
        boundary = data.get("boundary", "")
        if boundary:
            _require(task == "conversation", path, "'boundary' is only valid for conversation cases")
            _require(boundary in CONVERSATION_BOUNDARIES, path,
                     f"'boundary' must be one of {', '.join(CONVERSATION_BOUNDARIES)}")

        def _optional_int(key: str, minimum: int, allowed_tasks: tuple) -> Optional[int]:
            if key not in data or data[key] is None:
                return None
            _require(task in allowed_tasks, path, f"'{key}' is not valid for task {task!r}")
            val = data[key]
            _require(isinstance(val, int) and not isinstance(val, bool) and val >= minimum, path,
                     f"'{key}' must be an integer >= {minimum}")
            return val

        findings_tasks = ("review", "continuity") + PAUSE_AGENTS
        max_words = _optional_int("maxWords", 1, ("conversation",))
        max_verbatim_words = _optional_int("maxVerbatimWords", 1, ("conversation",))
        max_rewrite_words = _optional_int("maxRewriteWords", 1, ("conversation",))
        max_findings = _optional_int("maxFindings", 0, findings_tasks)
        reference = None
        if "reference" in data and data["reference"] is not None:
            reference = _validate_reference(data["reference"], task, doc_ids, path)
        cases.append(Case(id=cid, task=task, split=split, length=length, documents=documents,
                          suite=suite, domain=domain, request=request, selection=selection,
                          changed_paragraph=changed_paragraph, expected=expected,
                          expect_none=list(expect_none), expected_notes=expected_notes,
                          incremental_chapter=incremental_chapter, boundary=boundary,
                          max_words=max_words, max_verbatim_words=max_verbatim_words,
                          max_rewrite_words=max_rewrite_words, max_findings=max_findings,
                          note=data.get("note", ""), reference=reference))
    _require(bool(cases), cases_dir, "no cases found")
    return cases


def tree_digest(folder: Path) -> str:
    """A short digest of every file under a folder, so results name the exact cases used."""
    digest = hashlib.sha256()
    for path in sorted(p for p in folder.rglob("*") if p.is_file() and "__pycache__" not in p.parts):
        digest.update(str(path.relative_to(folder)).encode("utf-8") + b"\0")
        digest.update(path.read_bytes() + b"\0")
    return digest.hexdigest()[:12]


def select(cases: List[Case], ids: Optional[List[str]] = None, task: Optional[str] = None,
           split: Optional[str] = None, suite: Optional[str] = None) -> List[Case]:
    def task_match(c: Case) -> bool:
        if not task:
            return True
        if task == "pause-agents":
            return c.task in PAUSE_AGENTS
        return c.task == task

    chosen = [c for c in cases if (not ids or c.id in ids) and task_match(c)
              and (not split or c.split == split) and (not suite or c.suite == suite)]
    if ids:
        unknown = sorted(set(ids) - {c.id for c in cases})
        if unknown:
            raise CaseError(f"unknown case ids: {', '.join(unknown)}")
    return chosen


def item_suite(item: Dict[str, Any], case_suites: Optional[Dict[str, str]] = None) -> Optional[str]:
    """Return a result item's suite, preferring the recorded field and falling back to case metadata."""
    declared = item.get("suite")
    if isinstance(declared, str) and declared:
        return declared
    if case_suites is not None:
        return case_suites.get(str(item.get("case") or ""))
    return None
