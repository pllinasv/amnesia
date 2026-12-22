"""Writes demo.jsonl: a made-up session in the shape of a Claude Code log."""
import json, pathlib

rows, n = [], 0

def add(**kw):
    global n
    n += 1
    rows.append({"uuid": f"u{n}", "cwd": "/home/dev/shop-api", "isSidechain": False,
                 "timestamp": f"2026-01-15T{9 + n // 60:02}:{n % 60:02}:00.000Z", **kw})
    return f"u{n}"

def human(text):
    return add(type="user", origin={"kind": "human"}, message={"role": "user", "content": text})

def queued(text):
    add(type="attachment", attachment={"type": "queued_command", "origin": {"kind": "human"}, "prompt": text})

def tool(name, inp, out="ok", error=False, extra=None):
    add(type="assistant", message={"content": [{"type": "tool_use", "id": f"t{n}", "name": name, "input": inp}]})
    add(type="user", toolUseResult=extra or {}, message={"content": [
        {"type": "tool_result", "tool_use_id": f"t{n - 1}", "content": out, "is_error": error}]})

def edit(path):
    tool("Edit", {"file_path": f"/home/dev/shop-api/{path}"})

def compact(pre, post, summary, kept=(), files=()):
    add(type="system", subtype="compact_boundary", compactMetadata={
        "trigger": "auto", "preTokens": pre, "postTokens": post, "preservedMessages": {"uuids": list(kept)}})
    add(type="user", isCompactSummary=True, message={"role": "user", "content": summary})
    for f in files:
        add(type="attachment", attachment={"type": "file", "filename": f"/home/dev/shop-api/{f}"})

rows.append({"type": "ai-title", "aiTitle": "Add refunds to the orders API"})
human("Add a refunds endpoint to the orders API. Never edit files under db/migrations, the DBA team owns them.")
human("Store all amounts as integer cents. Don't use floats for money anywhere.")
tool("AskUserQuestion", {"questions": []}, extra={"answers": {
    "Should partial refunds be allowed?": "Yes, up to 3 per order"}})
edit("src/refunds/handler.py")
edit("src/refunds/models.py")
edit("tests/test_refunds.py")
edit("config/feature_flags.yaml")
queued("The refund flag must stay disabled in production until Marta signs off (queued while busy).")
tool("Bash", {"command": "pytest tests/test_refunds.py -k idempotency", "description": "Run idempotency tests"},
     "Exit code 1\nIntegrityError: duplicate key value violates unique constraint refunds_order_id_key", True)
human("Always return 409 when the same idempotency key is sent twice.")
last = human("Now write the webhook that notifies the warehouse.")
compact(214_300, 11_800, """This session is being continued from a previous conversation.
1. Primary Request and Intent:
   - Add a refunds endpoint to the orders API, then a webhook that notifies the warehouse.
   - Files under db/migrations are owned by the DBA team.
2. Key Technical Concepts:
   - Amounts are stored as integer cents, not floats.
3. Files and Code Sections:
   - src/refunds/handler.py: new POST /orders/{id}/refunds endpoint
   - src/refunds/models.py: Refund model with amount_cents
   - tests/test_refunds.py: 14 tests
4. Pending Tasks:
   - Return 409 when the same idempotency key is sent twice.
   - Write the warehouse webhook.""", kept=[last], files=["src/refunds/handler.py"])

human("Sign the webhook body with HMAC-SHA256 and retry at most 5 times.")
human("Avoid adding Celery, only use the existing job queue.")
edit("src/webhooks/warehouse.py")
edit("src/jobs/retry.py")
tool("Bash", {"command": "python scripts/send_test_hook.py", "description": "Send a test webhook"},
     "Exit code 1\nssl.SSLError: certificate verify failed: staging uses a self-signed certificate", True)
human("Can you also log the response time of every delivery attempt?")
human("Make sure customer emails never appear in the logs.")
compact(187_900, 9_400, """This session is being continued from a previous conversation.
1. Primary Request and Intent:
   - Webhook that notifies the warehouse about refunds, signed with HMAC-SHA256, with retries.
2. Files and Code Sections:
   - src/webhooks/warehouse.py: builds and signs the webhook body
   - src/jobs/retry.py: runs deliveries on the existing job queue
3. Pending Tasks:
   - Log the response time of every delivery attempt.""", files=["src/webhooks/warehouse.py"])

out = pathlib.Path(__file__).with_name("demo.jsonl")
out.write_text("".join(json.dumps(r) + "\n" for r in rows))
