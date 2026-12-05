"""Prompt templates: a [system] and a [user] section with {{placeholders}}."""

from __future__ import annotations

import hashlib
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Optional

from .cases import PAUSE_AGENTS, Case, Document

PLACEHOLDER = re.compile(r"\{\{(\w+)\}\}")

AGENT_META: Dict[str, Dict[str, str]] = {
    "weak-prose": {
        "name": "Weak prose",
        "focus": "clichés, flat telling, bloated filler, and overwritten prose in fiction; must stay quiet on crisp fiction and technical nonfiction",
    },
    "clarity": {
        "name": "Clarity",
        "focus": "ambiguous pronouns, unclear dialogue attribution, muddled spatial blocking, and tangled syntax that obscure meaning; must stay quiet on clear fiction and clear technical nonfiction",
    },
    "open-questions": {
        "name": "Open questions",
        "focus": "creative questions opening unexplored directions, unspoken motives, or dropped setups in fiction; must stay quiet on resolved scenes and technical nonfiction",
    },
    "pov-tense": {
        "name": "Point of view and tense",
        "focus": "unintentional head-hopping, perspective breaks, and narrative verb-tense drift in fiction; must stay quiet on consistent fiction and technical nonfiction",
    },
    "repetition": {
        "name": "Repetition",
        "focus": "unintentional close echo words, repeated character tics or gestures, and monotonous repeated sentence openings in fiction; must stay quiet on varied fiction and intentional technical terminology in nonfiction",
    },
}


def agent_schema(agent: str) -> dict:
    """Structured JSON schema for a single background agent's findings."""
    return {
        "type": "object",
        "properties": {
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": {"type": "string", "enum": [agent]},
                        "text": {"type": "string"},
                        "passages": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "document": {"type": "string"},
                                    "quote": {"type": "string"},
                                },
                                "required": ["document", "quote"],
                            },
                        },
                    },
                    "required": ["kind", "text", "passages"],
                },
            },
        },
        "required": ["findings"],
    }


PAUSE_COMBINED_SCHEMA = {
    "type": "object",
    "properties": {
        "findings": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": list(PAUSE_AGENTS)},
                    "text": {"type": "string"},
                    "passages": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "document": {"type": "string"},
                                "quote": {"type": "string"},
                            },
                            "required": ["document", "quote"],
                        },
                    },
                },
                "required": ["kind", "text", "passages"],
            },
        },
    },
    "required": ["findings"],
}


def is_combined_pause_prompt(name: Optional[str]) -> bool:
    """Whether a prompt template checks all five pause-triggered agents in one pass."""
    return bool(name) and name.startswith("pause-combined")

REVIEW_SCHEMA = {
    "type": "object",
    "properties": {
        "findings": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["suggestion", "question", "disconnect"]},
                    "text": {"type": "string"},
                    "passages": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "document": {"type": "string"},
                                "quote": {"type": "string"},
                            },
                            "required": ["document", "quote"],
                        },
                    },
                },
                "required": ["kind", "text", "passages"],
            },
        },
    },
    "required": ["findings"],
}

STORY_NOTES_SCHEMA = {
    "type": "object",
    "properties": {
        "entries": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "category": {"type": "string", "enum": ["character", "place", "object", "timeline"]},
                    "entity": {"type": "string"},
                    "fact": {"type": "string"},
                    "quote": {"type": "string"},
                },
                "required": ["category", "entity", "fact", "quote"],
            },
        },
    },
    "required": ["entries"],
}

TIMELINE_SCHEMA = {
    "type": "object",
    "properties": {
        "entries": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "when": {"type": "string"},
                    "event": {"type": "string"},
                    "quote": {"type": "string"},
                },
                "required": ["when", "event", "quote"],
            },
        },
    },
    "required": ["entries"],
}

CONTINUITY_SCHEMA = {
    "type": "object",
    "properties": {
        "findings": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["disconnect"]},
                    "text": {"type": "string"},
                    "passages": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "document": {"type": "string"},
                                "quote": {"type": "string"},
                            },
                            "required": ["document", "quote"],
                        },
                    },
                },
                "required": ["kind", "text", "passages"],
            },
        },
    },
    "required": ["findings"],
}

JUDGE_CRITERIA = ("usefulness", "grounding", "restraint", "coverage")

TASK_JUDGE_CRITERIA = {
    "conversation": ("usefulness", "grounding", "restraint"),
    "review": ("usefulness", "grounding", "restraint", "coverage"),
    "agent": ("usefulness", "grounding", "restraint", "coverage"),
    "continuity": ("usefulness", "grounding", "restraint", "coverage"),
}


def judge_family_for_task(task: str) -> str:
    """Map any eval task (including future per-agent tasks) to its judge prompt family."""
    if task in ("conversation", "review", "continuity"):
        return task
    return "agent"


def judge_criteria_for_task(task: str) -> tuple:
    """Return the per-dimension judge criteria evaluated for a task."""
    return TASK_JUDGE_CRITERIA[judge_family_for_task(task)]


def judge_template_name(task: str, criterion: str) -> str:
    """Prompt template stem for judging one criterion of a task."""
    return f"judge-{judge_family_for_task(task)}-{criterion}"


JUDGE_DIMENSION_SCHEMA = {
    "type": "object",
    "properties": {
        "score": {"type": "string", "enum": ["1", "2", "3", "4", "5", "unknown"]},
        "rationale": {"type": "string"},
    },
    "required": ["score", "rationale"],
}


class PromptError(Exception):
    pass


@dataclass
class Template:
    name: str
    system: str
    user: str
    digest: str

    def render(self, values: Dict[str, str]) -> List[dict]:
        def fill(text: str) -> str:
            def sub(match: "re.Match[str]") -> str:
                key = match.group(1)
                if key not in values:
                    raise PromptError(f"prompt '{self.name}' needs a value for {{{{{key}}}}}")
                return values[key]
            return PLACEHOLDER.sub(sub, text)

        return [{"role": "system", "content": fill(self.system)},
                {"role": "user", "content": fill(self.user)}]


def load_template(path: Path) -> Template:
    raw = path.read_text(encoding="utf-8")
    match = re.fullmatch(r"\[system\]\n(.*?)\n\[user\]\n(.*)", raw, re.S)
    if not match:
        raise PromptError(f"{path}: expected a [system] section followed by a [user] section")
    digest = hashlib.sha256(raw.encode("utf-8")).hexdigest()[:12]
    return Template(name=path.stem, system=match.group(1).strip(), user=match.group(2).strip(),
                    digest=digest)


def load_templates(folder: Path) -> Dict[str, Template]:
    templates = {p.stem: load_template(p) for p in sorted(folder.glob("*.txt"))}
    judge_required = tuple(
        f"judge-{family}-{criterion}"
        for family, criteria in TASK_JUDGE_CRITERIA.items()
        for criterion in criteria
    )
    required = ("conversation", "review", "story-notes", "timeline", "continuity",
                *judge_required, *PAUSE_AGENTS)
    for name in required:
        if name not in templates:
            raise PromptError(f"{folder}: missing {name}.txt")
    return templates


def render_documents(documents: List[Document]) -> str:
    return "\n\n".join(
        f'<document id="{d.id}" title="{d.title}">\n{d.text.strip()}\n</document>'
        for d in documents
    )


def render_story_notes(entries: List[dict]) -> str:
    """Format merged story-note entries by category and entity with provenance."""
    if not entries:
        return "(no story notes extracted)"
    headings = {
        "character": "Characters",
        "place": "Places",
        "object": "Objects",
        "timeline": "Timeline",
    }
    by_cat: Dict[str, Dict[str, List[dict]]] = {}
    for entry in entries:
        cat = entry["category"]
        entity = entry["entity"]
        by_cat.setdefault(cat, {}).setdefault(entity, []).append(entry)
    blocks: List[str] = []
    for cat in ("character", "place", "object", "timeline"):
        entities = by_cat.get(cat)
        if not entities:
            continue
        lines = [f"## {headings[cat]}"]
        for entity, items in entities.items():
            lines.append(f"### {entity}")
            for item in items:
                lines.append(
                    f'- [{item["document"]}] {item["fact"]} (quote: "{item["quote"]}")'
                )
        blocks.append("\n".join(lines))
    return "\n\n".join(blocks)


def render_timeline(entries: List[dict]) -> str:
    """Format merged timeline entries in chapter order with provenance."""
    if not entries:
        return "(no timeline entries extracted)"
    lines = [
        f'- [{item["document"]}] {item["when"]}: {item["event"]} (quote: "{item["quote"]}")'
        for item in entries
    ]
    return "\n".join(lines)


def chapter_values(document: Document) -> Dict[str, str]:
    return {
        "document": render_documents([document]),
        "document_id": document.id,
        "document_title": document.title,
    }


def continuity_values(
    document: Document,
    entries: List[dict],
    timeline_entries: Optional[List[dict]] = None,
) -> Dict[str, str]:
    values = chapter_values(document)
    other_chapters = [e for e in entries if e.get("document") != document.id]
    other_timeline = [e for e in (timeline_entries or []) if e.get("document") != document.id]
    values["story_notes"] = render_story_notes(other_chapters)
    values["timeline"] = render_timeline(other_timeline)
    return values


def case_values(case: Case) -> Dict[str, str]:
    from .cases import request_text

    selection = ""
    if case.selection:
        selection = f"\nThe writer has selected this passage:\n<selection>\n{case.selection}\n</selection>\n"
    changed = ""
    if case.changed_paragraph:
        changed = (
            "\nThe writer just edited this paragraph:\n"
            f"<changed_paragraph>\n{case.changed_paragraph}\n</changed_paragraph>\n"
        )
    meta = AGENT_META.get(case.task, {
        "name": case.task.replace("-", " ").title(),
        "focus": f"issues within the {case.task} agent's scope",
    })
    return {
        "documents": render_documents(case.documents),
        "selection": selection,
        "changed_paragraph": changed,
        "request": request_text(case.request) if case.request else "",
        "agent_name": meta["name"],
        "agent_focus": meta["focus"],
        "domain": case.domain.replace("-", " "),
    }
