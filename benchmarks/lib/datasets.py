"""Dataset acquisition for the memory and RAG suites.

Datasets are never redistributed with the harness (same policy as graphify
BENCHMARKS.md and the OpenViking RAG benchmark). `ensure` downloads each
dataset from its official source into ``benchmarks/datasets/<name>/`` and
records url + sha256 in a MANIFEST.json for reproducibility. When an upstream
URL moves, the manifest error tells you the manual layout to produce.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
import urllib.request
import zipfile
from dataclasses import dataclass
from typing import Any

DOWNLOAD_TIMEOUT_S = 600
CHUNK = 1 << 16


class DatasetError(RuntimeError):
    pass


@dataclass(frozen=True)
class DatasetSpec:
    name: str
    urls: tuple[str, ...]
    relative: str          # file produced inside datasets/<name>/
    manual_hint: str
    extra: tuple[tuple[str, str], ...] = ()   # (url, relative) companions


SPECS: dict[str, DatasetSpec] = {
    "locomo": DatasetSpec(
        name="locomo",
        urls=(
            "https://raw.githubusercontent.com/snap-research/LOCOMO/main/locomo10.json",
            "https://raw.githubusercontent.com/snap-research/LOCOMO/main/data/locomo10.json",
            "https://github.com/snap-research/LOCOMO/raw/main/locomo10.json",
        ),
        relative="locomo10.json",
        manual_hint=(
            "Clone https://github.com/snap-research/LOCOMO and copy "
            "locomo10.json into datasets/locomo/locomo10.json"
        ),
    ),
    "longmemeval_s": DatasetSpec(
        name="longmemeval_s",
        urls=(
            "https://huggingface.co/datasets/xiaowu0162/longmemeval/resolve/main/longmemeval_s",
            "https://huggingface.co/datasets/xiaowu0162/LongMemEval/resolve/main/longmemeval_s",
        ),
        relative="LongMemEval_S.json",
        manual_hint=(
            "Download https://huggingface.co/datasets/xiaowu0162/longmemeval "
            "file longmemeval_s into datasets/longmemeval/LongMemEval_S.json"
        ),
    ),
    "qasper": DatasetSpec(
        name="qasper",
        urls=(
            "https://ai2-public-datasets.s3.amazonaws.com/qasper/qasper-train-and-dev.zip",
        ),
        relative="qasper-train-dev.json",
        manual_hint=(
            "Download qasper-train-and-dev.zip from the Qasper repo "
            "(https://github.com/allenai/qasper) and unpack "
            "qasper-train-dev.json into datasets/qasper/"
        ),
    ),
    "financebench": DatasetSpec(
        name="financebench",
        urls=(
            "https://raw.githubusercontent.com/patronus-ai/financebench/main/financebench_open_source.jsonl",
            "https://github.com/patronus-ai/financebench/raw/main/financebench_open_source.jsonl",
        ),
        relative="financebench_open_source.jsonl",
        manual_hint=(
            "Clone https://github.com/patronus-ai/financebench and copy "
            "financebench_open_source.jsonl into datasets/financebench/"
        ),
    ),
    "personamem_32k": DatasetSpec(
        name="personamem_32k",
        urls=(
            "https://huggingface.co/datasets/bowen-upenn/PersonaMem/resolve/main/questions_32k.csv",
        ),
        relative="questions_32k.csv",
        extra=((
            "https://huggingface.co/datasets/bowen-upenn/PersonaMem/resolve/main/shared_contexts_32k.jsonl",
            "shared_contexts_32k.jsonl",
        ),),
        manual_hint=(
            "Download questions_32k.csv and shared_contexts_32k.jsonl from "
            "https://huggingface.co/datasets/bowen-upenn/PersonaMem into "
            "datasets/personamem_32k/"
        ),
    ),
}


def datasets_root(base: str) -> str:
    """Dataset root as given by ``--datasets-dir`` (default benchmarks/datasets)."""
    return base


def _sha256(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        while True:
            block = handle.read(CHUNK)
            if not block:
                break
            digest.update(block)
    return digest.hexdigest()


def _download(url: str, dest: str) -> None:
    request = urllib.request.Request(
        url, headers={"User-Agent": "atlas-bench-harness/0.1"})
    with urllib.request.urlopen(request, timeout=DOWNLOAD_TIMEOUT_S) as resp:
        total = int(resp.headers.get("Content-Length", "0") or 0)
        done = 0
        with open(dest + ".part", "wb") as out:
            while True:
                block = resp.read(CHUNK)
                if not block:
                    break
                out.write(block)
                done += len(block)
                if total:
                    pct = min(100, done * 100 // total)
                    sys.stderr.write(f"\r  {url.split('/')[-1]} {pct}% ({done})")
                    sys.stderr.flush()
    sys.stderr.write("\n")
    os.replace(dest + ".part", dest)


def ensure_dataset(name: str, base: str, force: bool = False) -> str:
    """Download/verify one dataset; returns its absolute file path."""
    spec = SPECS.get(name)
    if spec is None:
        raise DatasetError(f"unknown dataset: {name} (known: {sorted(SPECS)})")
    root = os.path.join(datasets_root(base), spec.name)
    os.makedirs(root, exist_ok=True)
    final = os.path.join(root, spec.relative)
    extra_paths = [os.path.join(root, relative) for _, relative in spec.extra]
    manifest_path = os.path.join(root, "MANIFEST.json")
    if (os.path.exists(final)
            and all(os.path.exists(path) for path in extra_paths)
            and not force):
        return final

    errors: list[str] = []
    for url in spec.urls:
        try:
            if url.endswith(".zip"):
                archive = os.path.join(root, os.path.basename(url))
                _download(url, archive)
                with zipfile.ZipFile(archive) as zf:
                    member = next(
                        (m for m in zf.namelist()
                         if m.endswith("qasper-train-dev.json")), None)
                    if member is None:
                        raise DatasetError("zip has no qasper-train-dev.json")
                    with open(final, "wb") as out:
                        out.write(zf.read(member))
                os.remove(archive)
            else:
                _download(url, final)
            files = [{
                "url": url, "relative": spec.relative,
                "sha256": _sha256(final),
                "bytes": os.path.getsize(final),
            }]
            for extra_url, relative in spec.extra:
                extra_path = os.path.join(root, relative)
                _download(extra_url, extra_path)
                files.append({
                    "url": extra_url, "relative": relative,
                    "sha256": _sha256(extra_path),
                    "bytes": os.path.getsize(extra_path),
                })
        except Exception as exc:  # noqa: BLE001 - report, try next URL
            errors.append(f"{url}: {exc}")
            continue
        manifest = {"dataset": spec.name, "url": url,
                    "sha256": files[0]["sha256"],
                    "bytes": files[0]["bytes"],
                    "files": files}
        with open(manifest_path, "w") as handle:
            json.dump(manifest, handle, indent=2)
        return final

    raise DatasetError(
        f"cannot fetch dataset {name}. Tried:\n  " + "\n  ".join(errors)
        + f"\nManual layout: {spec.manual_hint}"
    )


def dataset_path(name: str, base: str) -> str:
    spec = SPECS[name]
    return os.path.join(datasets_root(base), spec.name, spec.relative)


def describe(name: str, base: str) -> dict[str, Any]:
    spec = SPECS[name]
    final = dataset_path(name, base)
    manifest: dict[str, Any] = {}
    if os.path.exists(os.path.join(datasets_root(base), spec.name, "MANIFEST.json")):
        with open(os.path.join(datasets_root(base), spec.name, "MANIFEST.json")) as fh:
            manifest = json.load(fh)
    return {
        "dataset": name,
        "present": os.path.exists(final),
        "path": final,
        "primary_url": spec.urls[0],
        "manifest": manifest or None,
    }
