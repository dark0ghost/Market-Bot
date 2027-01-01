"""
Agreement between sentiment labels and realized price outcomes.

The bot records every news item twice (plan 09, stage C):
  * the LLM / FinBERT sentiment label (`llm_label`, `llm_score`, model),
  * a forward-return outcome label per horizon (`1h`, `1d`, ...), built from
    recorded price samples after the horizon passes.

`trader-bot --export-labels labels.jsonl` writes both kinds of labels as JSONL;
this script reads them and prints how often the sentiment calls the direction
right — the check that has to pass before investing in more SFT data.

Usage:
    python training/data_collection/agreement.py labels.jsonl
"""

from __future__ import annotations

import argparse
import json
import math
from collections import defaultdict
from pathlib import Path


def _direction(label: str | None) -> str | None:
    if not label:
        return None
    label = label.strip().lower()
    if label in ("positive", "pos", "2"):
        return "positive"
    if label in ("negative", "neg", "0"):
        return "negative"
    if label in ("neutral", "neu", "1"):
        return "neutral"
    return None


def _pearson(xs: list[float], ys: list[float]) -> float | None:
    n = len(xs)
    if n < 2 or n != len(ys):
        return None
    mx = sum(xs) / n
    my = sum(ys) / n
    cov = sum((x - mx) * (y - my) for x, y in zip(xs, ys))
    vx = sum((x - mx) ** 2 for x in xs)
    vy = sum((y - my) ** 2 for y in ys)
    if vx <= 0 or vy <= 0:
        return None
    return cov / math.sqrt(vx * vy)


def summarize(rows: list[dict]) -> dict[str, dict]:
    """Group labelled rows by horizon and compute agreement statistics."""
    by_horizon: dict[str, list[dict]] = defaultdict(list)
    for row in rows:
        horizon = row.get("horizon")
        ret = row.get("forward_return")
        if horizon is None or ret is None:
            continue
        if _direction(row.get("llm_label")) is None:
            continue
        by_horizon[horizon].append(row)

    out: dict[str, dict] = {}
    for horizon, group in sorted(by_horizon.items()):
        directional = [r for r in group if _direction(r["llm_label"]) in ("positive", "negative")]
        correct = 0
        for row in directional:
            ret = float(row["forward_return"])
            label = _direction(row["llm_label"])
            if label == "positive" and ret > 0:
                correct += 1
            elif label == "negative" and ret < 0:
                correct += 1
        by_label: dict[str, list[float]] = defaultdict(list)
        for row in group:
            by_label[_direction(row["llm_label"])].append(float(row["forward_return"]))
        scores = [
            float(r["llm_score"])
            for r in group
            if r.get("llm_score") is not None
        ]
        returns = [
            float(r["forward_return"])
            for r in group
            if r.get("llm_score") is not None
        ]
        out[horizon] = {
            "n": len(group),
            "directional": len(directional),
            "correct": correct,
            "agreement": (correct / len(directional)) if directional else None,
            "by_label": {
                label: {
                    "n": len(values),
                    "mean_return": sum(values) / len(values) if values else None,
                }
                for label, values in by_label.items()
            },
            "pearson_score_return": _pearson(scores, returns),
        }
    return out


def print_report(stats: dict[str, dict]) -> None:
    if not stats:
        print("No rows with both an LLM and an outcome label.")
        return
    for horizon, s in stats.items():
        agree = (
            f"{s['agreement'] * 100:.1f}% ({s['correct']}/{s['directional']})"
            if s["agreement"] is not None
            else "n/a"
        )
        print(f"horizon {horizon}: n={s['n']}, directional agreement={agree}")
        for label in ("positive", "neutral", "negative"):
            info = s["by_label"].get(label)
            if not info:
                continue
            mean = (
                f"{info['mean_return'] * 100:+.2f}%"
                if info["mean_return"] is not None
                else "n/a"
            )
            print(f"  {label:<8} n={info['n']:<4} mean forward return={mean}")
        corr = s["pearson_score_return"]
        print(
            "  pearson(score, return)="
            + (f"{corr:+.3f}" if corr is not None else "n/a")
        )


def load_rows(path: Path) -> list[dict]:
    rows = []
    with path.open(encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if line:
                rows.append(json.loads(line))
    return rows


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Compare LLM/FinBERT sentiment labels with realized outcomes"
    )
    parser.add_argument(
        "labels",
        nargs="?",
        default="labels.jsonl",
        help="JSONL from `trader-bot --export-labels`",
    )
    args = parser.parse_args()
    path = Path(args.labels)
    if not path.exists():
        raise SystemExit(
            f"{path} not found: run `trader-bot --export-labels {path}` first"
        )
    print_report(summarize(load_rows(path)))


if __name__ == "__main__":
    main()
