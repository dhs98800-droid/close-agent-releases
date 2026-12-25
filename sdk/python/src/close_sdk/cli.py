"""Tiny CLI helper: run one task through the SDK against a real runtime."""

from __future__ import annotations

import argparse
import sys

from .api import CloseAgent, CloseAgentConfig


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Run one prompt through the Close Agent SDK")
    parser.add_argument("task", nargs="?")
    parser.add_argument("--provider", default="mock")
    parser.add_argument("--model", default="mock-model")
    parser.add_argument("--cwd", default=None)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    task = args.task if args.task is not None else sys.stdin.read()
    if not task.strip():
        parser.error("task is required (argument or stdin)")
    cfg = CloseAgentConfig(provider=args.provider, model=args.model, cwd=args.cwd)
    with CloseAgent(cfg) as agent:
        result = agent.run(task)
    if args.json:
        import json

        print(json.dumps({
            "session_id": result.session_id,
            "final_response": result.final_response,
            "finish_reason": result.finish_reason,
            "events": result.events,
        }, ensure_ascii=False))
    else:
        print(result.final_response)
    return 0 if result.finish_reason not in ("error",) else 1


if __name__ == "__main__":
    raise SystemExit(main())
