"""Shared config loader: every path is resolved from this file, not the cwd."""

from pathlib import Path

import yaml

HERE = Path(__file__).parent
ROOT = HERE.parents[1]

with open(HERE / "config.yaml") as f:
    CONFIG = yaml.safe_load(f)

# Paths in config.yaml are relative to the repo root.
CONFIG["training"]["output_dir"] = str(ROOT / CONFIG["training"]["output_dir"])
CONFIG["onnx"]["output_path"] = str(ROOT / CONFIG["onnx"]["output_path"])
