"""Run one task through Close Agent using the Python SDK.

Usage:
    CLOSE_BIN=/path/to/close python3 examples/minimal.py "say hello"
"""

import sys

from close_sdk import CloseAgent, CloseAgentConfig


def main() -> int:
    task = sys.argv[1] if len(sys.argv) > 1 else "hello"
    with CloseAgent(CloseAgentConfig(provider="mock", model="mock-model")) as agent:
        result = agent.run(task)
        print(result.final_response)
        print("finish:", result.finish_reason)
        print("events:", len(result.events))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
