#!/usr/bin/env python3
"""Generate publication-grade NeurIPS vector figure from real 37-TCAS LLM results."""

import json
import sys
from pathlib import Path
import numpy as np
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import matplotlib.patches as mpatches

plt.rcParams.update({
    "font.family": "sans-serif",
    "font.sans-serif": ["Helvetica", "DejaVu Sans", "Arial"],
    "axes.edgecolor": "#CBD5E1",
    "axes.linewidth": 0.8,
    "pdf.fonttype": 42,
    "ps.fonttype": 42,
})

NAVY   = "#1E3A5F"
BLUE   = "#2B6CB0"
GREEN  = "#1B7F5C"
TEAL   = "#0F766E"
AMBER  = "#C05621"
CORAL  = "#C53030"
SLATE  = "#475569"
MUTED  = "#64748B"
BORDER = "#CBD5E1"

MODEL_LABELS = {
    "gemini:gemini-helium:minimal": "Gemini 4 Helium\n(Cloud, minimal)",
    "ollama:qwen3.8:latest:off":    "Qwen3.8 27.3B\n(Local RTX, off)",
    "ollama:qwen2.5:7b:none":       "Qwen2.5 7.6B\n(Local RTX)",
}
SHORT_LABELS = {
    "gemini:gemini-helium:minimal": "Helium (min)",
    "ollama:qwen3.8:latest:off":    "Qwen3.8 27B",
    "ollama:qwen2.5:7b:none":       "Qwen2.5 7B",
}


def main():
    in_path = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent / "tcas_llm_results.json"
    out_pdf = Path(sys.argv[2]) if len(sys.argv) > 2 else Path(__file__).resolve().parent / "fig_tcas_llm_repair.pdf"
    data = json.loads(in_path.read_text(encoding="utf-8"))
    exps = data["experiments"]
    vids = data["variant_ids"]
    n_tot = len(vids)

    by_key = {(e["config_id"], e["regime"]): e for e in exps}
    models = []
    for e in exps:
        if e["config_id"] not in models:
            models.append(e["config_id"])

    fig = plt.figure(figsize=(11.4, 4.35))
    gs = fig.add_gridspec(1, 2, width_ratios=[1.12, 1.32], wspace=0.36)

    # --- Panel (a): Grouped Bar Chart (First Try vs After Feedback across models x regimes) ---
    ax = fig.add_subplot(gs[0])
    ax.set_facecolor("#FAFBFD")
    ax.grid(True, axis="y", linestyle="--", linewidth=0.55, color="#CBD5E1", alpha=0.85, zorder=0)

    bars_meta = []
    tick_short = {
        "gemini:gemini-helium:minimal": "Helium",
        "ollama:qwen3.8:latest:off":    "Qwen3.8",
        "ollama:qwen2.5:7b:none":       "Qwen2.5",
    }
    for cid in models:
        for reg, reg_lbl in [("exact", "Exact\n(Z3)"), ("partial", "Partial\n(Z3+Rep)")]:
            e = by_key.get((cid, reg))
            if not e:
                continue
            s = e["summary"]
            bars_meta.append((
                f"{tick_short.get(cid, cid)}\n{reg_lbl}",
                s["attempt1_exact_fixes"],
                s["after_feedback_exact_fixes"],
                s["feedback_gain"],
                reg,
            ))

    x = np.arange(len(bars_meta))
    w = 0.37
    t1 = [b[1] for b in bars_meta]
    t2 = [b[2] for b in bars_meta]

    b1 = ax.bar(x - w/2, t1, width=w, color=BLUE, edgecolor="white", lw=0.6, label="First Try (Attempt 1)", zorder=3)
    b2 = ax.bar(x + w/2, t2, width=w, color=GREEN, edgecolor="white", lw=0.6, label="After Verifier Feedback (≤2 tries)", zorder=3)

    for rect, v in zip(b1, t1):
        ax.text(rect.get_x() + rect.get_width()/2, v + 0.6, f"{v}",
                ha="center", va="bottom", fontsize=7.0, fontweight="bold", color=NAVY)
    for rect, v, meta in zip(b2, t2, bars_meta):
        gain = meta[3]
        lbl = f"{v}\n(+{gain})" if gain > 0 else f"{v}"
        y_pos = v + 0.55
        bbox_kw = dict(boxstyle="round,pad=0.10", fc="#FAFBFD", ec="none", alpha=0.92) if (gain > 0 and v >= 33) else None
        ax.text(rect.get_x() + rect.get_width()/2, y_pos, lbl,
                ha="center", va="bottom", fontsize=6.6, fontweight="bold", color=GREEN,
                linespacing=0.92, zorder=5, bbox=bbox_kw)

    # Subtle vertical dividers between models
    for k in range(1, len(models)):
        ax.axvline(k * 2 - 0.5, color=MUTED, linestyle=":", linewidth=0.85, zorder=2)

    ax.axhline(n_tot, color=SLATE, linestyle="--", linewidth=0.8, alpha=0.55)
    ax.text(len(bars_meta) - 0.45, n_tot + 0.5, f"{n_tot}/{n_tot}", ha="right", va="bottom", fontsize=6.6, color=SLATE)

    ax.set_xticks(x)
    ax.set_xticklabels([b[0] for b in bars_meta], fontsize=6.8)
    ax.set_ylim(0, n_tot + 11.0)
    ax.set_ylabel("Faults Fixed (1,545/1,545 Oracle Match)", fontsize=8.0, fontweight="bold", color="#1E293B")
    ax.set_title("(a) Exact TCAS Fixes: First Try vs. Verifier Feedback", fontsize=8.7, fontweight="bold", color=NAVY, pad=8)
    ax.legend(loc="upper right", fontsize=6.7, frameon=True, facecolor="white", edgecolor=BORDER)
    ax.tick_params(axis="y", labelsize=7.4)

    # --- Panel (b): Per-Fault 37-Variant Outcome Matrix ---
    ax2 = fig.add_subplot(gs[1])
    rows_exp = []
    for cid in models:
        for reg in ("exact", "partial"):
            if (cid, reg) in by_key:
                rows_exp.append((f"{SHORT_LABELS.get(cid, cid)} ({reg})", by_key[(cid, reg)]))

    nrows = len(rows_exp)
    ncols = len(vids)
    # States: 0=Fix Try 1, 1=Fix Try 2 (Feedback), 2=Wrong Released Past Partial Gate, 3=Blocked/Unresolved
    col_map = {
        "T1": "#1B7F5C",  # Fixed on Try 1
        "T2": "#2B6CB0",  # Fixed after Verifier Feedback
        "WR": "#D97706",  # Wrong patch slipped past partial finite gate
        "NO": "#FEE2E2",  # Rejected by verifier / unresolved
    }

    for i, (rlbl, exp) in enumerate(rows_exp):
        vmap = {v["variant"]: v for v in exp["variants"]}
        for j, vid in enumerate(vids):
            vr = vmap[vid]
            if vr["attempt1_exact_fix"]:
                st = "T1"
            elif vr["final_exact_fix"]:
                st = "T2"
            elif vr["final_gate_released"] and not vr["final_exact_fix"]:
                st = "WR"
            else:
                st = "NO"
            rect = mpatches.Rectangle((j - 0.45, i - 0.40), 0.90, 0.80,
                                      facecolor=col_map[st], edgecolor="white", linewidth=0.5)
            ax2.add_patch(rect)

    ax2.set_xlim(-0.5, ncols - 0.5)
    ax2.set_ylim(nrows - 0.5, -0.5)
    ax2.set_xticks(range(0, ncols, 2))
    ax2.set_xticklabels([f"v{vids[j]}" for j in range(0, ncols, 2)], fontsize=6.0, rotation=45, ha="right")
    ax2.set_yticks(range(nrows))
    ax2.set_yticklabels([r[0] for r in rows_exp], fontsize=7.0)
    for sp in ax2.spines.values():
        sp.set_visible(False)
    ax2.tick_params(length=0)
    ax2.set_xlabel("Siemens TCAS Fault Variant ID (37 retained variants)", fontsize=7.8, fontweight="bold", color="#1E293B")
    ax2.set_title("(b) Per-Fault Repair Outcome Across All 37 Variants", fontsize=8.7, fontweight="bold", color=NAVY, pad=8)

    p1 = mpatches.Patch(color="#1B7F5C", label="Fixed Try 1")
    p2 = mpatches.Patch(color="#2B6CB0", label="Fixed Try 2 (Feedback)")
    p3 = mpatches.Patch(color="#D97706", label="Slipped Past Partial Gate")
    p4 = mpatches.Patch(color="#FEE2E2", label="Refused / Unresolved")
    ax2.legend(handles=[p1, p2, p3, p4], loc="upper center", bbox_to_anchor=(0.48, -0.20),
               ncol=2, fontsize=6.7, frameon=False)

    fig.subplots_adjust(left=0.06, right=0.985, top=0.90, bottom=0.22)
    fig.savefig(out_pdf, bbox_inches="tight", pad_inches=0.08)
    plt.close(fig)
    print("Saved figure:", out_pdf)


if __name__ == "__main__":
    main()
