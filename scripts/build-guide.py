#!/usr/bin/env python3
"""Build docs/guide/index.html, the interactive beginner's guide.

The page is docs/guide/template.html with three things filled in: the code
excerpts below, a SPECIMEN receipt image, and the commit they came from.
Excerpts are found by the text of their first and last lines, so the build
fails, rather than showing the wrong code, when that text has gone.

The diagrams, test counts and eval scores are written in the template. Update
them there when they change.

Run from the repo root, with the code to show already committed:
    make guide
"""

import base64
import json
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GUIDE = ROOT / "docs/guide"
RECEIPT = ROOT / "fixtures/receipts/specimen-receipt-001.png"
CRATES = "crates/"
# What the page quotes or links to. The last commit to touch any of it is the
# one its links point at.
SOURCES = ["crates", "docs/adr", "fixtures"]


def cut(path, first, is_last):
    """Lines of `path` from the first containing `first` to the next `is_last`."""
    lines = (ROOT / path).read_text().split("\n")
    start = find(lines, 0, len(lines), first, path)
    for end in range(start, len(lines)):
        if is_last(lines[end]):
            return start, end + 1, lines
    raise SystemExit(f"{path}: no end found for the excerpt starting {first!r}")


def find(lines, start, end, text, path):
    for index in range(start, end):
        if text in lines[index]:
            return index
    raise SystemExit(f"{path}: {text!r} not found; update scripts/build-guide.py")


def stop(name, title, intro, path, first, is_last, notes):
    """One stop of the walkthrough. A note is (title, text, from, to)."""
    start, end, lines = cut(path, first, is_last)
    placed = []
    for heading, text, note_from, note_to in notes:
        a = find(lines, start, end, note_from, path)
        b = find(lines, a, end, note_to, path)
        placed.append({"t": heading, "p": text, "a": a + 1, "b": b + 1})
    return {
        "name": name,
        "title": title,
        "intro": intro,
        "path": path,
        "start": start + 1,
        "end": end,
        "text": "\n".join(lines[start:end]),
        "notes": placed,
    }


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


END = lambda line: line == "}"  # noqa: E731

STOPS = [
    stop(
        "1. Events",
        "Everything that can happen to a document",
        "An enum lists the possible kinds of event. Rust makes sure the code that reads events handles every one of them.",
        CRATES + "docflow-core/src/events.rs",
        "/// Something that happened to a document",
        END,
        [
            (
                "Seven possible events",
                "This is the whole vocabulary of the system. If it isn’t here, it can’t be recorded.",
                "pub enum DocumentEvent",
                "Uploaded {",
            ),
            (
                "Doubt has its own event",
                "A broken rule flags a field and says why. It doesn’t throw away the other values.",
                "FieldFlagged {",
                "},",
            ),
            (
                "People leave a trail",
                "A review records the decision and who made it.",
                "FieldReviewed {",
                "},",
            ),
            (
                "Failure is an event too",
                "It says where it failed, why, and whether another try could help.",
                "ProcessingFailed {",
                "},",
            ),
        ],
    ),
    stop(
        "2. Upload",
        "Accepting a file",
        "The web handler behind POST /documents. The order of these steps is the interesting part.",
        CRATES + "docflow-api/src/documents.rs",
        "pub async fn upload(",
        END,
        [
            (
                "Check before storing",
                "Size first, then the real file type.",
                "if upload.bytes.len()",
                "let media_type",
            ),
            (
                "Bytes, then the event",
                "The file is stored before anything points to it. The comment explains what happens if the next step fails.",
                "// Store bytes before",
                "map_err(|err| Problem::unavailable",
            ),
            (
                "Append at position 0",
                "The 0 means “I expect this log to be empty”. If it isn’t, the write is refused.",
                ".append(id, 0",
                ".map_err",
            ),
            (
                "Start the work",
                "If Restate can’t be reached, the caller hears about it instead of getting a false “accepted”.",
                "if let Err(error) = state.processing",
                "}",
            ),
            (
                "202 Accepted",
                "“I have it and I’m working on it”, with the address to check later.",
                "StatusCode::ACCEPTED",
                "Json(body)",
            ),
        ],
    ),
    stop(
        "3. Database",
        "One table that can’t be edited",
        "The whole event log is one Postgres table, and the database itself enforces the rules.",
        CRATES + "docflow-store/migrations/20261218000000_create_events.sql",
        "CREATE TABLE events",
        lambda l: "FOR EACH ROW EXECUTE" in l,
        [
            (
                "No two events in one place",
                "If two programs try to write event 5 of the same document, one succeeds and the other is told to look again.",
                "CONSTRAINT events_document_sequence_key",
                "UNIQUE",
            ),
            (
                "Edits are refused",
                "Any attempt to change or delete an event raises an error, even from a database console.",
                "CREATE TRIGGER",
                "EXECUTE",
            ),
            (
                "When it happened",
                "The database adds the time, so every program agrees on the clock.",
                "recorded_at",
                "DEFAULT now()",
            ),
        ],
    ),
    stop(
        "4. Workflow",
        "Try, record, wait, try again",
        "The heart of the worker. It’s an ordinary loop, but each journal step is remembered by Restate, so a crash in the middle is safe.",
        CRATES + "docflow-worker/src/process.rs",
        "    for attempt in 1..=max_attempts",
        lambda l: l == "    }",
        [
            (
                "A remembered step",
                "Restate saves the result under the name “extract”. After a crash, the saved answer is used and the model isn’t asked again.",
                "let outcome = journal",
                ".await?;",
            ),
            (
                "Success leaves the loop",
                "A good answer is recorded, checked and completed, and the function returns.",
                "Attempt::Extracted",
                "return Ok(summary)",
            ),
            (
                "Should it stop?",
                "Yes, if trying again can’t help or this was the last attempt.",
                "let gave_up",
                "let gave_up",
            ),
            (
                "Write the failure down",
                "The failure goes in the event log before anything else happens.",
                "let event = DocumentEvent::ProcessingFailed",
                ".await?;",
            ),
            (
                "A wait that survives",
                "Restate holds this timer, so restarting the worker doesn’t reset it.",
                "journal.sleep",
                "journal.sleep",
            ),
        ],
    ),
    stop(
        "5. The model",
        "Asking a question with a fixed answer sheet",
        "This builds the request to the vision model. The format is the common OpenAI one, so many servers understand it.",
        CRATES + "docflow-extract/src/client.rs",
        "fn request_body",
        lambda l: l == "    }",
        [
            (
                "The picture",
                "The page travels inside the request as text, using base64 encoding.",
                "let image_url",
                "let image_url",
            ),
            (
                "Instructions, then the page",
                "The system prompt sets the rules. The user message carries the question and the image.",
                '"messages"',
                "],",
            ),
            (
                "The answer sheet",
                "The server only lets the model write JSON that fits this schema.",
                '"response_format"',
                "},",
            ),
            (
                "No creativity",
                "Temperature 0 asks for the most likely reading every time.",
                '"temperature"',
                '"temperature"',
            ),
        ],
    ),
    stop(
        "6. Safe to repeat",
        "Writing once, even when asked twice",
        "Suppose the worker saves its events and crashes before Restate hears about it. The step will run again. This function makes that harmless.",
        CRATES + "docflow-worker/src/append.rs",
        "pub async fn append_once",
        END,
        [
            (
                "The normal case",
                "The log is where we expected it to be, so the events go in.",
                "match store.append",
                "Ok(_) => return",
            ),
            (
                "Someone got there first",
                "The position is taken. Load what’s there and compare.",
                "Err(EventStoreError::Conflict",
                ".unwrap_or_default();",
            ),
            (
                "One expected exception",
                "The web API may have noted that it couldn’t start the work. This code is running, so that was wrong. Step over the note.",
                "let start_failures = written",
                "after = expected",
            ),
            (
                "It was us",
                "The same events are already there, so an earlier try worked. Report success and write nothing.",
                "let ours = rest",
                "return Ok(after",
            ),
            (
                "It wasn’t us",
                "A different program changed the document. Stop, rather than guess.",
                "if start_failures == 0",
                ")));",
            ),
        ],
    ),
    stop(
        "7. The rules",
        "Do the lines add up?",
        "One of the three receipt rules, from a function that takes values in and gives flags out. That makes it easy to test.",
        CRATES + "docflow-core/src/reconcile.rs",
        "    if let Some(FieldValue::Money {",
        lambda l: l == "    }",
        [
            (
                "Find the total",
                "Only continue if there is a total and it’s money.",
                "if let Some(FieldValue::Money",
                'find("total")',
            ),
            (
                "Add up the lines",
                "This gives nothing if the lines can’t be compared, for example when the currencies differ.",
                "line_item_sum",
                "line_item_sum",
            ),
            (
                "Allow for rounding",
                "A penny or two of difference is fine. More than that isn’t.",
                ".abs()",
                ".abs()",
            ),
            (
                "Tell the reviewer why",
                "The flag includes both numbers. They’re whole pence, which avoids decimal rounding errors.",
                "flags.push",
                "});",
            ),
        ],
    ),
    stop(
        "8. Status",
        "Working out where things stand",
        "Nothing is looked up here. The status is calculated from the events every time someone asks.",
        CRATES + "docflow-core/src/state.rs",
        "    pub fn status(",
        lambda l: l == "    }",
        [
            (
                "Failure comes first",
                "If the latest thing that happened was a failure, that’s the status. A later success clears it.",
                "if let Some((stage",
                "}",
            ),
            (
                "Who still needs to look?",
                "Keep only the fields that aren’t settled: unsure or flagged, and not yet reviewed.",
                "let pending_fields",
                ".collect();",
            ),
            (
                "Ready means ready",
                "Only when that list is empty and something was read from the page.",
                "return if pending_fields.is_empty()",
                "};",
            ),
            (
                "Still in progress",
                "Otherwise, it depends on whether the page has been classified.",
                "if self.kind.is_some()",
                "DocumentStatus::Received",
            ),
        ],
    ),
]


def main():
    if git("status", "--porcelain", "--", *SOURCES):
        raise SystemExit(f"commit your changes to {', '.join(SOURCES)} first")
    rev, date = git("log", "-1", "--format=%h %cs", "--", *SOURCES).split()

    start, end, lines = cut(
        CRATES + "docflow-worker/src/tests.rs", "async fn a_failed_attempt_is_recorded", END
    )
    # Starts one line up, at #[tokio::test].
    test = {"start": start, "text": "\n".join(lines[start - 1 : end])}
    # `</` is escaped so no excerpt can close the page's script element.
    code = json.dumps({"stops": STOPS, "test": test}, ensure_ascii=False).replace("</", "<\\/")
    image = "data:image/png;base64," + base64.b64encode(RECEIPT.read_bytes()).decode()

    page = (GUIDE / "template.html").read_text()
    for key, value in {"REV": rev, "DATE": date, "IMG": image, "CODE": code}.items():
        page = page.replace("{{" + key + "}}", value)
    (GUIDE / "index.html").write_text(page)
    print(f"wrote docs/guide/index.html from {rev}")


if __name__ == "__main__":
    main()
