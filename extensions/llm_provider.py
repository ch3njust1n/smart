"""External LLM proposer bridge for `python extensions/adapt.py --stdio`.

Connects an untrusted cloud (Gemini) or local (Ollama) language model to SMART's
two-attempt JSON-lines adaptation protocol without giving the model host access,
signing keys, or raw causal histories.

Example:
    python extensions/llm_provider.py --provider ollama --model qwen3.8:latest --think off
    python extensions/llm_provider.py --provider gemini --model gemini-helium --thinking minimal
"""

import argparse
import json
import os
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EX = ROOT / "examples" / "minimal"


def extract_smart_code(text: str) -> str:
    """Extract a single `impl ...` or `guard ...` SMART-Lang block from model output."""
    if not text:
        return ""
    fenced = re.findall(r"```(?:smart|rust|c|text|)?\s*\n(.*?)```", text, flags=re.S | re.I)
    for block in fenced:
        b = block.strip()
        if re.search(r"\b(impl|guard)\s+[\w.]+\s+v\d+", b):
            return b
    m = re.search(r"((?:impl|guard)\s+[\w.]+\s+v\d+\s*\{.*\})", text, flags=re.S)
    return m.group(1).strip() if m else text.strip()


def call_ollama(model: str, messages: list[dict], think: str, timeout: float) -> str:
    url = os.environ.get("OLLAMA_URL", "http://127.0.0.1:11434/api/chat")
    payload: dict = {
        "model": model,
        "messages": messages,
        "stream": False,
        "options": {"temperature": 0.0, "num_predict": 1024},
    }
    if think == "off":
        payload["think"] = False
    elif think == "on":
        payload["think"] = True
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    return (data.get("message") or {}).get("content", "")


def call_gemini(model: str, messages: list[dict], thinking: str, timeout: float) -> str:
    from google import genai
    from google.genai import types

    api_key = os.environ.get("GEMINI_API_KEY") or os.environ.get("GOOGLE_API_KEY")
    if not api_key:
        raise RuntimeError("Set GEMINI_API_KEY or GOOGLE_API_KEY for --provider gemini")
    client = genai.Client(api_key=api_key, http_options={"timeout": int(timeout * 1000)})
    sys_parts = [m["content"] for m in messages if m["role"] == "system"]
    contents = [
        types.Content(
            role="model" if m["role"] == "assistant" else "user",
            parts=[types.Part.from_text(text=m["content"])],
        )
        for m in messages
        if m["role"] != "system"
    ]
    cfg: dict = {"temperature": 0.0, "max_output_tokens": 1024}
    if sys_parts:
        cfg["system_instruction"] = "\n\n".join(sys_parts)
    if thinking and thinking != "none":
        cfg["thinking_config"] = types.ThinkingConfig(thinking_level=thinking.upper())
    resp = client.models.generate_content(
        model=model, contents=contents, config=types.GenerateContentConfig(**cfg)
    )
    return resp.text or ""


def build_initial_prompt(envelope_text: str, baseline_text: str, task: str, notice: dict) -> list[dict]:
    system = (
        "You are an untrusted SMART-Lang patch proposer. Return ONLY a valid SMART-Lang "
        "`impl <cell_id> v2 { ... }` block inside a fenced code block. Do not modify the contract."
    )
    user = (
        f"Contract envelope:\n```smart\n{envelope_text.strip()}\n```\n\n"
        f"Current baseline implementation:\n```smart\n{baseline_text.strip()}\n```\n\n"
        f"Host signal notice (sanitized): {json.dumps(notice)}\n\n"
        f"Task: {task}"
    )
    return [{"role": "system", "content": system}, {"role": "user", "content": user}]


def main() -> int:
    ap = argparse.ArgumentParser(description="Drive `extensions/adapt.py --stdio` with a real LLM.")
    ap.add_argument("--provider", choices=["ollama", "gemini"], default="ollama")
    ap.add_argument("--model", default="qwen3.8:latest")
    ap.add_argument("--think", choices=["off", "on", "none"], default="off", help="Ollama thinking mode")
    ap.add_argument("--thinking", default="minimal", help="Gemini thinking level (minimal/low/medium/high)")
    ap.add_argument("--timeout", type=float, default=60.0, help="Per-call wall-clock deadline (seconds)")
    ap.add_argument(
        "--task",
        default="Add support for the Student tier with a 15% discount while preserving Free, Pro, Enterprise, and coupon behavior.",
    )
    args = ap.parse_args()

    envelope_text = (EX / "envelope.smart").read_text(encoding="utf-8")
    baseline_text = (EX / "impl_v1.smart").read_text(encoding="utf-8")

    proc = subprocess.Popen(
        [sys.executable, str(ROOT / "extensions" / "adapt.py"), "--stdio"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        cwd=str(ROOT),
    )
    assert proc.stdin is not None and proc.stdout is not None
    messages: list[dict] | None = None
    try:
        for line in proc.stdout:
            line = line.strip()
            if not line:
                continue
            msg = json.loads(line)
            if "verdict" in msg and "version" in msg:
                print(json.dumps(msg), flush=True)
                break
            if messages is None:
                messages = build_initial_prompt(envelope_text, baseline_text, args.task, msg)
            else:
                messages.append({
                    "role": "user",
                    "content": (
                        f"Your previous proposal was rejected by SMART's verifier gate: "
                        f"{json.dumps(msg)}. Return a corrected `impl payments.calculate_discount v2` block."
                    ),
                })
            if args.provider == "ollama":
                raw = call_ollama(args.model, messages, args.think, args.timeout)
            else:
                raw = call_gemini(args.model, messages, args.thinking, args.timeout)
            code = extract_smart_code(raw)
            messages.append({"role": "assistant", "content": f"```smart\n{code}\n```"})
            proc.stdin.write(json.dumps(code) + "\n")
            proc.stdin.flush()
    finally:
        proc.stdin.close()
        proc.stdout.close()
        rc = proc.wait(timeout=30)
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
