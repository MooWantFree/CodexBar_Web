"""Conservative client-side estimates, never server inference measurements.

The first interval starts at task_started; later ones start at the last matching
tool result (or the previous response if no tools were called). Usage timestamps
end intervals. This excludes known tool waits and between-turn idle time, while
including preparation, queueing, retries and transport overhead. Missing or
overlapping boundaries have no estimate. State is JSON-compatible for tail scans.
"""

from __future__ import annotations

from datetime import datetime
from typing import Any


def observe_request_timing(
    turns: dict[str, Any], row: dict[str, Any], turn_id: str | None,
) -> float | None:
    payload = row.get("payload") or {}
    if not isinstance(payload, dict) or not turn_id:
        return None
    kind, event = row.get("type"), payload.get("type")
    try:
        stamp = datetime.fromisoformat(str(row.get("timestamp")))
        if stamp.tzinfo is None:
            return None
        now = stamp.timestamp()
    except (ValueError, TypeError, OverflowError):
        turns.pop(turn_id, None)
        return None

    if kind == "event_msg" and event == "task_started":
        # A repeated context/start must not reopen a completed request interval.
        turns.setdefault(turn_id, {"boundary": now, "pending": [], "seen": {}})
        return None
    if kind == "event_msg" and event in {"task_complete", "turn_aborted"}:
        turns.pop(turn_id, None)
        return None
    state = turns.get(turn_id)
    if not isinstance(state, dict):
        return None
    pending = state["pending"]

    if kind == "response_item":
        call_id = payload.get("call_id")
        if event in {"function_call", "custom_tool_call"}:
            if not call_id:
                state["boundary"] = None
            elif call_id not in pending:
                pending.append(call_id)
        elif event in {"function_call_output", "custom_tool_call_output"} and call_id:
            if call_id in pending:
                pending.remove(call_id)
                # Model steps overlapping an unfinished tool are not attributable.
                state["boundary"] = now if not pending else None
            else:
                # An unmatched result implies a missing call/start boundary.
                state["boundary"] = None
        return None
    if kind == "compacted":
        state["boundary"] = None
        return None
    if kind != "token_usage_record":
        return None
    response_id = payload.get("response_id")
    if not response_id:
        state["boundary"] = None
        return None
    seen = state["seen"]
    if response_id in seen:
        return seen[response_id]
    boundary = state.get("boundary")
    elapsed = now - boundary if isinstance(boundary, (int, float)) else None
    elapsed = elapsed if elapsed is not None and elapsed > 0 else None
    # Calls emitted by this response run after its usage record. Their entire
    # wait is excluded from the next sample by waiting for matching results.
    state["boundary"] = now if not pending else None
    seen[response_id] = elapsed
    if len(seen) > 32:
        del seen[next(iter(seen))]
    return elapsed
