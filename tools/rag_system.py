#!/usr/bin/env python3
"""Lightweight local RAG pipeline for NexusAI OS repository content.

Features:
- Build a TF-IDF index from local text/code/docs files.
- Retrieve top-k relevant chunks for a question.
- Optional answer generation via Azure OpenAI Chat Completions.

Environment variables for answer/chat mode:
- AZURE_OPENAI_ENDPOINT
- AZURE_OPENAI_API_KEY
- AZURE_OPENAI_DEPLOYMENT
- AZURE_OPENAI_API_VERSION (optional, default 2024-10-21)
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import sys
import time
import urllib.error
import urllib.request
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, Iterable, List, Sequence, Tuple


DEFAULT_EXTENSIONS = {
	".md",
	".txt",
	".rs",
	".py",
	".toml",
	".yaml",
	".yml",
}

DEFAULT_EXCLUDES = {
	".git",
	".state",
	"target",
	"qemu",
	"third_party",
	".venv",
	"__pycache__",
}

SOURCE_PRESETS: Dict[str, Dict[str, Sequence[str]]] = {
	"full": {
		"include_extensions": tuple(sorted(DEFAULT_EXTENSIONS)),
		"include_prefixes": (),
		"exclude_prefixes": (),
	},
	"docs-only": {
		"include_extensions": (".md", ".txt", ".yaml", ".yml"),
		"include_prefixes": (
			"docs/",
			"README.md",
			"SECURITY.md",
			"COMPLIANCE_",
			"next-steps.md",
		),
		"exclude_prefixes": (),
	},
	"kernel-only": {
		"include_extensions": (".rs",),
		"include_prefixes": (
			"src/kernel/",
		),
		"exclude_prefixes": (),
	},
}

TOKEN_RE = re.compile(r"[A-Za-z0-9_]{2,}")
WHITESPACE_RE = re.compile(r"\s+")


@dataclass
class Chunk:
	path: str
	start_line: int
	end_line: int
	text: str


def tokenize(text: str) -> List[str]:
	return [m.group(0).lower() for m in TOKEN_RE.finditer(text)]


def normalize_text(text: str) -> str:
	return WHITESPACE_RE.sub(" ", text).strip()


def normalize_extensions(extensions: Sequence[str]) -> List[str]:
	return [ext if ext.startswith(".") else f".{ext}" for ext in extensions]


def resolve_source_preset(name: str) -> Dict[str, Sequence[str]]:
	try:
		preset = SOURCE_PRESETS[name]
	except KeyError as exc:
		raise ValueError(
			f"Unknown source preset: {name}. Available: {', '.join(sorted(SOURCE_PRESETS))}"
		) from exc
	return {
		"include_extensions": list(preset.get("include_extensions", ())),
		"include_prefixes": list(preset.get("include_prefixes", ())),
		"exclude_prefixes": list(preset.get("exclude_prefixes", ())),
	}


def path_matches_prefixes(path: str, include_prefixes: Sequence[str], exclude_prefixes: Sequence[str]) -> bool:
	if include_prefixes and not any(path.startswith(prefix) for prefix in include_prefixes):
		return False
	if exclude_prefixes and any(path.startswith(prefix) for prefix in exclude_prefixes):
		return False
	return True


def iter_source_files(
	root: Path,
	include_extensions: Sequence[str],
	excludes: Sequence[str],
	include_prefixes: Sequence[str] = (),
	exclude_prefixes: Sequence[str] = (),
) -> Iterable[Path]:
	include_set = {ext.lower() for ext in include_extensions}
	exclude_set = set(excludes)
	for dirpath, dirnames, filenames in os.walk(root):
		dirnames[:] = [d for d in dirnames if d not in exclude_set]
		for filename in filenames:
			p = Path(dirpath) / filename
			if p.suffix.lower() not in include_set:
				continue
			rel_path = str(p.relative_to(root))
			if not path_matches_prefixes(rel_path, include_prefixes, exclude_prefixes):
				continue
			yield p


def chunk_file_text(text: str, max_chars: int = 700, overlap_chars: int = 120) -> List[Tuple[int, int, str]]:
	lines = text.splitlines()
	if not lines:
		return []

	chunks: List[Tuple[int, int, str]] = []
	start = 0
	while start < len(lines):
		total = 0
		end = start
		while end < len(lines):
			line_len = len(lines[end]) + 1
			if total + line_len > max_chars and end > start:
				break
			total += line_len
			end += 1

		chunk_text = "\n".join(lines[start:end]).strip()
		if chunk_text:
			chunks.append((start + 1, end, chunk_text))

		if end >= len(lines):
			break

		overlap = 0
		next_start = end
		while next_start > start:
			line_len = len(lines[next_start - 1]) + 1
			if overlap + line_len > overlap_chars:
				break
			overlap += line_len
			next_start -= 1
		start = next_start if next_start > start else end

	return chunks


def collect_chunks(
	root: Path,
	include_extensions: Sequence[str],
	excludes: Sequence[str],
	include_prefixes: Sequence[str] = (),
	exclude_prefixes: Sequence[str] = (),
) -> List[Chunk]:
	chunks: List[Chunk] = []
	for path in iter_source_files(root, include_extensions, excludes, include_prefixes, exclude_prefixes):
		try:
			text = path.read_text(encoding="utf-8", errors="ignore")
		except OSError:
			continue
		rel = str(path.relative_to(root))
		for start_line, end_line, chunk_text in chunk_file_text(text):
			normalized = normalize_text(chunk_text)
			if normalized:
				chunks.append(
					Chunk(
						path=rel,
						start_line=start_line,
						end_line=end_line,
						text=normalized,
					)
				)
	return chunks


def build_tfidf(chunks: Sequence[Chunk]) -> Dict[str, object]:
	doc_tokens: List[Counter[str]] = []
	df: Counter[str] = Counter()
	for chunk in chunks:
		counts = Counter(tokenize(chunk.text))
		if not counts:
			doc_tokens.append(Counter())
			continue
		doc_tokens.append(counts)
		for term in counts.keys():
			df[term] += 1

	n_docs = max(1, len(chunks))
	idf: Dict[str, float] = {}
	for term, term_df in df.items():
		idf[term] = math.log((n_docs + 1) / (term_df + 1)) + 1.0

	indexed_chunks: List[Dict[str, object]] = []
	for idx, chunk in enumerate(chunks):
		counts = doc_tokens[idx]
		total_terms = sum(counts.values())
		if total_terms == 0:
			continue

		weights: Dict[str, float] = {}
		for term, count in counts.items():
			tf = count / total_terms
			weights[term] = tf * idf.get(term, 0.0)

		norm = math.sqrt(sum(v * v for v in weights.values()))
		if norm == 0.0:
			continue

		indexed_chunks.append(
			{
				"id": len(indexed_chunks),
				"path": chunk.path,
				"start_line": chunk.start_line,
				"end_line": chunk.end_line,
				"text": chunk.text,
				"terms": sorted(counts.keys()),
				"weights": weights,
				"norm": norm,
			}
		)

	return {
		"version": 1,
		"created_at": int(time.time()),
		"chunk_count": len(indexed_chunks),
		"idf": idf,
		"chunks": indexed_chunks,
	}


def save_index(index: Dict[str, object], out_path: Path) -> None:
	out_path.parent.mkdir(parents=True, exist_ok=True)
	out_path.write_text(json.dumps(index), encoding="utf-8")


def load_index(index_path: Path) -> Dict[str, object]:
	raw = index_path.read_text(encoding="utf-8")
	return json.loads(raw)


def chunk_terms(chunk: Dict[str, object]) -> Sequence[str]:
	terms = chunk.get("terms")
	if isinstance(terms, list) and all(isinstance(term, str) for term in terms):
		return terms
	text = chunk.get("text", "")
	return sorted(set(tokenize(str(text))))


def filter_index_chunks(index: Dict[str, object], source_preset: str) -> List[Dict[str, object]]:
	chunks = index.get("chunks", [])
	if not isinstance(chunks, list):
		return []
	if source_preset == "full":
		return chunks
	preset = resolve_source_preset(source_preset)
	include_prefixes = preset["include_prefixes"]
	exclude_prefixes = preset["exclude_prefixes"]
	include_extensions = {ext.lower() for ext in preset["include_extensions"]}
	filtered: List[Dict[str, object]] = []
	for chunk in chunks:
		path = str(chunk.get("path", ""))
		suffix = Path(path).suffix.lower()
		if suffix not in include_extensions:
			continue
		if not path_matches_prefixes(path, include_prefixes, exclude_prefixes):
			continue
		filtered.append(chunk)
	return filtered


def build_query_weights(index: Dict[str, object], question: str) -> Tuple[Dict[str, float], float, List[str]]:
	idf = index.get("idf", {})
	if not isinstance(idf, dict):
		return {}, 0.0, []

	query_terms = tokenize(question)
	q_counts = Counter(query_terms)
	total_q = sum(q_counts.values())
	if total_q == 0:
		return {}, 0.0, []

	q_weights: Dict[str, float] = {}
	for term, count in q_counts.items():
		if term not in idf:
			continue
		tf = count / total_q
		q_weights[term] = tf * float(idf[term])

	q_norm = math.sqrt(sum(v * v for v in q_weights.values()))
	return q_weights, q_norm, query_terms


def tfidf_score_chunk(chunk: Dict[str, object], q_weights: Dict[str, float], q_norm: float) -> float:
	if q_norm == 0.0 or not q_weights:
		return 0.0
	weights = chunk.get("weights", {})
	if not isinstance(weights, dict):
		return 0.0

	dot = 0.0
	for term, q_weight in q_weights.items():
		dot += q_weight * float(weights.get(term, 0.0))
	if dot <= 0.0:
		return 0.0

	norm = float(chunk.get("norm", 0.0))
	if norm <= 0.0:
		return 0.0

	return dot / (q_norm * norm)


def keyword_score_chunk(
	chunk: Dict[str, object],
	question: str,
	query_terms: Sequence[str],
	q_weights: Dict[str, float],
) -> float:
	if not query_terms or not q_weights:
		return 0.0
	chunk_term_set = set(chunk_terms(chunk))
	query_term_set = {term for term in query_terms if term in q_weights}
	if not chunk_term_set or not query_term_set:
		return 0.0

	matched_weight = sum(q_weights[term] for term in query_term_set if term in chunk_term_set)
	total_weight = sum(q_weights[term] for term in query_term_set)
	if total_weight <= 0.0:
		return 0.0
	overlap = matched_weight / total_weight
	question_norm = normalize_text(question).lower()
	chunk_text = str(chunk.get("text", "")).lower()
	phrase_bonus = 0.2 if question_norm and question_norm in chunk_text else 0.0
	return min(1.0, overlap + phrase_bonus)


def chunk_text_penalty(chunk: Dict[str, object], source_preset: str) -> float:
	text = str(chunk.get("text", ""))
	path = str(chunk.get("path", ""))
	text_lower = text.lower()
	penalty = 1.0

	if source_preset == "docs-only":
		if path == "README.md":
			penalty *= 0.92
		if "## host-side rag workflow" in text_lower:
			penalty *= 0.55
		if "python3 tools/rag_system.py" in text_lower:
			penalty *= 0.45
		if "```bash" in text_lower or " --question " in text_lower or " --top-k " in text_lower:
			penalty *= 0.75
		if text_lower.count("python3 ") >= 2:
			penalty *= 0.75
		if path.startswith("docs/architecture/"):
			penalty *= 1.12
		elif path.startswith("docs/"):
			penalty *= 1.06
		elif path.startswith("COMPLIANCE_"):
			penalty *= 1.04

	return penalty


def default_max_per_path(source_preset: str) -> int:
	if source_preset == "docs-only":
		return 1
	return 2


def retrieval_results(
	index: Dict[str, object],
	question: str,
	top_k: int = 5,
	retrieval_mode: str = "hybrid",
	source_preset: str = "full",
	max_per_path: int = 2,
) -> List[Dict[str, object]]:
	if retrieval_mode not in {"tfidf", "keyword", "hybrid"}:
		raise ValueError("retrieval_mode must be one of: tfidf, keyword, hybrid")

	q_weights, q_norm, query_terms = build_query_weights(index, question)
	chunks = filter_index_chunks(index, source_preset)
	if not chunks:
		return []

	scored: List[Dict[str, object]] = []
	for chunk in chunks:
		tfidf_score = tfidf_score_chunk(chunk, q_weights, q_norm)
		keyword_score = keyword_score_chunk(chunk, question, query_terms, q_weights)
		if retrieval_mode == "tfidf":
			score = tfidf_score
		elif retrieval_mode == "keyword":
			score = keyword_score
		else:
			score = (0.7 * tfidf_score) + (0.3 * keyword_score)
		score *= chunk_text_penalty(chunk, source_preset)
		if score <= 0.0:
			continue
		scored.append(
			{
				"score": score,
				"tfidf_score": tfidf_score,
				"keyword_score": keyword_score,
				"chunk": chunk,
			}
		)

	scored.sort(key=lambda item: float(item["score"]), reverse=True)
	selected: List[Dict[str, object]] = []
	path_counts: Counter[str] = Counter()
	per_path_limit = max(1, max_per_path)
	for item in scored:
		path = str(item["chunk"].get("path", ""))
		if path_counts[path] >= per_path_limit:
			continue
		selected.append(item)
		path_counts[path] += 1
		if len(selected) >= max(1, top_k):
			break
	return selected


def query_index(
	index: Dict[str, object],
	question: str,
	top_k: int = 5,
	retrieval_mode: str = "hybrid",
	source_preset: str = "full",
	max_per_path: int = 2,
) -> List[Tuple[float, Dict[str, object]]]:
	return [
		(float(item["score"]), item["chunk"])
		for item in retrieval_results(index, question, top_k, retrieval_mode, source_preset, max_per_path)
	]


def format_context(retrieved: Sequence[Dict[str, object]]) -> str:
	parts: List[str] = []
	for rank, item in enumerate(retrieved, start=1):
		score = float(item["score"])
		chunk = item["chunk"]
		parts.append(
			"\n".join(
				[
					f"[Context {rank}]",
					f"source: {chunk['path']}:{chunk['start_line']}",
					f"score: {score:.4f}",
					str(chunk["text"]),
				]
			)
		)
	return "\n\n".join(parts)


def json_ready_results(retrieved: Sequence[Dict[str, object]]) -> List[Dict[str, object]]:
	results: List[Dict[str, object]] = []
	for rank, item in enumerate(retrieved, start=1):
		chunk = item["chunk"]
		results.append(
			{
				"rank": rank,
				"score": round(float(item["score"]), 6),
				"tfidf_score": round(float(item["tfidf_score"]), 6),
				"keyword_score": round(float(item["keyword_score"]), 6),
				"path": str(chunk.get("path", "")),
				"start_line": int(chunk.get("start_line", 0)),
				"end_line": int(chunk.get("end_line", 0)),
				"text": str(chunk.get("text", "")),
			}
		)
	return results


def azure_chat_completion(system_prompt: str, user_prompt: str, max_tokens: int) -> str:
	endpoint = os.environ.get("AZURE_OPENAI_ENDPOINT", "").strip()
	api_key = os.environ.get("AZURE_OPENAI_API_KEY", "").strip()
	deployment = os.environ.get("AZURE_OPENAI_DEPLOYMENT", "").strip()
	api_version = os.environ.get("AZURE_OPENAI_API_VERSION", "2024-10-21").strip()

	if not endpoint or not api_key or not deployment:
		raise RuntimeError(
			"Missing Azure OpenAI configuration. Set AZURE_OPENAI_ENDPOINT, "
			"AZURE_OPENAI_API_KEY, and AZURE_OPENAI_DEPLOYMENT."
		)

	endpoint = endpoint.rstrip("/")
	url = (
		f"{endpoint}/openai/deployments/{deployment}/chat/completions"
		f"?api-version={api_version}"
	)

	payload = {
		"messages": [
			{"role": "system", "content": system_prompt},
			{"role": "user", "content": user_prompt},
		],
		"temperature": 0.1,
		"max_tokens": max_tokens,
	}

	data = json.dumps(payload).encode("utf-8")
	req = urllib.request.Request(
		url,
		data=data,
		method="POST",
		headers={
			"Content-Type": "application/json",
			"api-key": api_key,
		},
	)
	try:
		with urllib.request.urlopen(req, timeout=45) as resp:
			body = resp.read().decode("utf-8", errors="replace")
	except urllib.error.HTTPError as exc:
		detail = exc.read().decode("utf-8", errors="replace")
		raise RuntimeError(f"Azure OpenAI HTTP {exc.code}: {detail}") from exc
	except urllib.error.URLError as exc:
		raise RuntimeError(f"Azure OpenAI request failed: {exc}") from exc

	parsed = json.loads(body)
	choices = parsed.get("choices") or []
	if not choices:
		raise RuntimeError("Azure OpenAI response missing choices")
	message = choices[0].get("message") or {}
	content = message.get("content")
	if not content:
		raise RuntimeError("Azure OpenAI response missing content")
	return str(content).strip()


def build_augmented_prompt(question: str, context: str) -> Tuple[str, str]:
	system_prompt = (
		"You are a repository assistant. "
		"Answer only from the supplied context when possible. "
		"If evidence is missing, clearly state uncertainty and what is missing."
	)
	user_prompt = (
		"Use the following retrieved context snippets to answer the question.\n\n"
		f"{context}\n\n"
		f"Question: {question}\n\n"
		"Answer with concise steps and cite source paths from the context."
	)
	return system_prompt, user_prompt


def build_runtime_options(args: argparse.Namespace) -> Dict[str, str]:
	source_preset = getattr(args, "source_preset", "full")
	max_per_path = getattr(args, "max_per_path", None)
	if max_per_path is None:
		max_per_path = default_max_per_path(source_preset)
	return {
		"retrieval_mode": getattr(args, "retrieval_mode", "hybrid"),
		"source_preset": source_preset,
		"max_per_path": str(max_per_path),
	}


def build_index_filters(args: argparse.Namespace) -> Dict[str, Sequence[str]]:
	preset = resolve_source_preset(args.preset)
	include_extensions = normalize_extensions(args.include_ext) if args.include_ext else list(preset["include_extensions"])
	include_prefixes = list(args.include_prefix) if args.include_prefix else list(preset["include_prefixes"])
	exclude_prefixes = list(args.exclude_prefix) if args.exclude_prefix else list(preset["exclude_prefixes"])
	excludes = list(args.exclude) if args.exclude else sorted(DEFAULT_EXCLUDES)
	return {
		"include_extensions": include_extensions,
		"include_prefixes": include_prefixes,
		"exclude_prefixes": exclude_prefixes,
		"exclude_dirs": excludes,
	}


def retrieval_payload(index: Dict[str, object], args: argparse.Namespace) -> Dict[str, object]:
	runtime = build_runtime_options(args)
	retrieved = retrieval_results(
		index,
		args.question,
		top_k=args.top_k,
		retrieval_mode=runtime["retrieval_mode"],
		source_preset=runtime["source_preset"],
		max_per_path=int(runtime["max_per_path"]),
	)
	context = format_context(retrieved)
	payload: Dict[str, object] = {
		"question": args.question,
		"top_k": args.top_k,
		"retrieval_mode": runtime["retrieval_mode"],
		"source_preset": runtime["source_preset"],
		"max_per_path": int(runtime["max_per_path"]),
		"index": {
			"version": int(index.get("version", 0)),
			"root": str(index.get("root", "")),
			"chunk_count": int(index.get("chunk_count", 0)),
			"created_at": int(index.get("created_at", 0)),
			"preset": str(index.get("preset", "custom")),
		},
		"result_count": len(retrieved),
		"results": json_ready_results(retrieved),
		"context": context,
	}
	return payload


def cmd_build(args: argparse.Namespace) -> int:
	root = Path(args.root).resolve()
	out = Path(args.out).resolve()
	filters = build_index_filters(args)

	chunks = collect_chunks(
		root,
		filters["include_extensions"],
		filters["exclude_dirs"],
		filters["include_prefixes"],
		filters["exclude_prefixes"],
	)
	index = build_tfidf(chunks)
	index["root"] = str(root)
	index["preset"] = args.preset
	index["include_extensions"] = list(filters["include_extensions"])
	index["include_prefixes"] = list(filters["include_prefixes"])
	index["exclude_prefixes"] = list(filters["exclude_prefixes"])
	index["exclude"] = list(filters["exclude_dirs"])
	save_index(index, out)

	print(f"Built RAG index: {out}")
	print(f"Indexed chunks: {index['chunk_count']}")
	print(f"Preset: {args.preset}")
	print(f"Source files extensions: {', '.join(filters['include_extensions'])}")
	return 0


def cmd_query(args: argparse.Namespace) -> int:
	index = load_index(Path(args.index).resolve())
	payload = retrieval_payload(index, args)
	results = payload["results"]
	if not results:
		print("No relevant context found.")
		return 1

	for result in results:
		print(
			f"[{result['rank']}] score={result['score']:.4f} "
			f"tfidf={result['tfidf_score']:.4f} keyword={result['keyword_score']:.4f} "
			f"source={result['path']}:{result['start_line']}"
		)
		print(result["text"])
		print()
	return 0


def cmd_json(args: argparse.Namespace) -> int:
	index = load_index(Path(args.index).resolve())
	payload = retrieval_payload(index, args)
	if args.include_answer:
		if payload["result_count"] == 0:
			payload["answer_mode"] = "none"
			payload["answer_error"] = "No relevant context found."
		else:
			system_prompt, user_prompt = build_augmented_prompt(args.question, str(payload["context"]))
			if args.offline:
				payload["answer_mode"] = "offline-prompt"
				payload["prompt"] = {
					"system": system_prompt,
					"user": user_prompt,
				}
			else:
				try:
					payload["answer_mode"] = "azure-openai"
					payload["answer"] = azure_chat_completion(system_prompt, user_prompt, max_tokens=args.max_tokens)
				except RuntimeError as exc:
					payload["answer_mode"] = "error"
					payload["answer_error"] = str(exc)
	print(json.dumps(payload, indent=2, sort_keys=True))
	return 0


def cmd_answer(args: argparse.Namespace) -> int:
	index = load_index(Path(args.index).resolve())
	payload = retrieval_payload(index, args)
	if payload["result_count"] == 0:
		print("No relevant context found.")
		return 1

	context = str(payload["context"])
	system_prompt, user_prompt = build_augmented_prompt(args.question, context)

	if args.offline:
		print("Offline mode: emitting augmented prompt.")
		print("=" * 72)
		print(system_prompt)
		print("-" * 72)
		print(user_prompt)
		return 0

	try:
		answer = azure_chat_completion(system_prompt, user_prompt, max_tokens=args.max_tokens)
	except RuntimeError as exc:
		print(f"RAG answer failed: {exc}")
		return 2

	print(answer)
	print("\nSources:")
	for result in payload["results"]:
		print(f"- {result['path']}:{result['start_line']} (score={result['score']:.4f})")
	return 0


def cmd_chat(args: argparse.Namespace) -> int:
	index = load_index(Path(args.index).resolve())
	print("RAG chat ready. Type 'exit' to quit.")
	while True:
		try:
			question = input("rag> ").strip()
		except EOFError:
			print()
			return 0

		if not question:
			continue
		if question.lower() in {"exit", "quit"}:
			return 0

		local_args = argparse.Namespace(
			index=args.index,
			question=question,
			top_k=args.top_k,
			max_tokens=args.max_tokens,
			offline=args.offline,
			retrieval_mode=args.retrieval_mode,
			source_preset=args.source_preset,
		)
		rc = cmd_answer(local_args)
		if rc != 0:
			print(f"(warning) command failed with code {rc}")


def add_runtime_query_args(parser: argparse.ArgumentParser) -> None:
	parser.add_argument("--index", default=".state/rag/index.json", help="Index path.")
	parser.add_argument("--question", required=True, help="Question to search for.")
	parser.add_argument("--top-k", type=int, default=5, help="Top results.")
	parser.add_argument("--max-per-path", type=int, default=None, help="Maximum results returned from the same file path. Defaults to 1 for docs-only, 2 otherwise.")
	parser.add_argument(
		"--retrieval-mode",
		choices=("hybrid", "tfidf", "keyword"),
		default="hybrid",
		help="Retrieval scoring mode.",
	)
	parser.add_argument(
		"--source-preset",
		choices=tuple(sorted(SOURCE_PRESETS)),
		default="full",
		help="Filter indexed chunks to a named source slice at query time.",
	)


def build_parser() -> argparse.ArgumentParser:
	parser = argparse.ArgumentParser(description="Local RAG tools for repository knowledge.")
	sub = parser.add_subparsers(dest="command", required=True)

	p_build = sub.add_parser("build", help="Build TF-IDF RAG index from local files.")
	p_build.add_argument("--root", default=".", help="Root folder to index.")
	p_build.add_argument("--out", default=".state/rag/index.json", help="Output index path.")
	p_build.add_argument(
		"--preset",
		choices=tuple(sorted(SOURCE_PRESETS)),
		default="full",
		help="Named source preset for index construction.",
	)
	p_build.add_argument(
		"--include-ext",
		nargs="+",
		default=None,
		help="Override file extensions to include.",
	)
	p_build.add_argument(
		"--exclude",
		nargs="+",
		default=None,
		help="Override directory names to exclude.",
	)
	p_build.add_argument(
		"--include-prefix",
		nargs="+",
		default=None,
		help="Optional relative-path prefixes to include.",
	)
	p_build.add_argument(
		"--exclude-prefix",
		nargs="+",
		default=None,
		help="Optional relative-path prefixes to exclude.",
	)
	p_build.set_defaults(func=cmd_build)

	p_query = sub.add_parser("query", help="Retrieve top-k context chunks for a question.")
	add_runtime_query_args(p_query)
	p_query.set_defaults(func=cmd_query)

	p_json = sub.add_parser("json", help="Emit machine-readable retrieval or answer output.")
	add_runtime_query_args(p_json)
	p_json.add_argument(
		"--include-answer",
		action="store_true",
		help="Include answer generation fields in the JSON output.",
	)
	p_json.add_argument("--max-tokens", type=int, default=400, help="Max completion tokens.")
	p_json.add_argument(
		"--offline",
		action="store_true",
		help="Do not call remote LLM; include the augmented prompt instead.",
	)
	p_json.set_defaults(func=cmd_json)

	p_answer = sub.add_parser("answer", help="Generate answer from retrieved context.")
	add_runtime_query_args(p_answer)
	p_answer.add_argument("--max-tokens", type=int, default=400, help="Max completion tokens.")
	p_answer.add_argument(
		"--offline",
		action="store_true",
		help="Do not call remote LLM; print augmented prompt instead.",
	)
	p_answer.set_defaults(func=cmd_answer)

	p_chat = sub.add_parser("chat", help="Interactive RAG chat.")
	p_chat.add_argument("--index", default=".state/rag/index.json", help="Index path.")
	p_chat.add_argument("--top-k", type=int, default=5, help="Top results.")
	p_chat.add_argument("--max-tokens", type=int, default=400, help="Max completion tokens.")
	p_chat.add_argument(
		"--retrieval-mode",
		choices=("hybrid", "tfidf", "keyword"),
		default="hybrid",
		help="Retrieval scoring mode.",
	)
	p_chat.add_argument(
		"--source-preset",
		choices=tuple(sorted(SOURCE_PRESETS)),
		default="full",
		help="Filter indexed chunks to a named source slice at query time.",
	)
	p_chat.add_argument(
		"--offline",
		action="store_true",
		help="Do not call remote LLM; print augmented prompt instead.",
	)
	p_chat.set_defaults(func=cmd_chat)

	return parser


def main(argv: Sequence[str] | None = None) -> int:
	parser = build_parser()
	args = parser.parse_args(argv)
	return int(args.func(args))


if __name__ == "__main__":
	sys.exit(main())
