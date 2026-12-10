"""Fresh local model studies. No installation, arbitrary tools, or live Forge writes.

python3 study.py prepare --source /path/to/old/prepared/stage-specs.json
python3 study.py retrieval
python3 study.py paired --runtime-report ../archive-replay.json
"""
import argparse
import copy
import hashlib
import json
from pathlib import Path
import statistics
import time
import urllib.request

import archived_editor as editor
import archived_retrieval as retrieval

HERE = Path(__file__).resolve().parent
MODEL = "qwen3.8:27b-dflash2-nvfp4"
EMBEDDER = "bge-m3:latest"
HOST = "http://127.0.0.1:11434"
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))
CASES = ("p106-r4", "p070-r14", "p070-r4", "p106-r5")
REQUIRED = {"idea_brief", "proposal_current", "proposal_review_summary", "review_corpus_bundle_v2", "score_lift_backlog", "proposal_fact_digest", "run_state"}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def save(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2, allow_nan=False) + "\n")


def load(path):
    return json.loads(Path(path).read_bytes())


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def post(path, value, timeout=1600):
    request = urllib.request.Request(HOST + path, data=compact(value).encode(), headers={"Content-Type": "application/json"})
    with HTTP.open(request, timeout=timeout) as response:
        return json.load(response)


def chat(messages, output=6144, context=65536):
    return post("/api/chat", {"model": MODEL, "messages": messages, "stream": False, "think": False,
        "format": "json", "keep_alive": "5m", "options": {"temperature": 0, "seed": 20261209, "num_ctx": context, "num_predict": output}})


def prepare(source):
    specs = [s for s in load(source) if s["name"] in CASES]
    assert len(specs) == 4
    for spec in specs:
        for file in spec["files"]:
            data = Path(file["path"]).read_bytes()
            assert sha(data) == file["sha256"]
            dest = HERE / "corpus" / spec["name"] / file["name"]
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
            file["path"] = str(dest.relative_to(HERE))
    save(HERE / "stage-specs.json", specs)
    root = Path.cwd() / ".chainworks/runs"
    manifest = []
    for source in sorted(root.glob("*/reviews/proposal/score-lift-backlog.json")):
        if any(p.is_symlink() for p in (source, *source.parents)):
            continue
        data = source.read_bytes()
        value = json.loads(data)
        if not isinstance(value.get("items"), list):
            continue
        run = source.parents[2].name
        dest = HERE / "retrieval-sources" / (run + ".json")
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
        manifest.append({"run_id": run, "source_path": str(source.relative_to(Path.cwd())), "snapshot_path": str(dest.relative_to(HERE)), "sha256": sha(data), "items": len(value["items"])})
    save(HERE / "retrieval-source-manifest.json", manifest)
    save(HERE / "protocol.json", {"schema_version": "review_context_local_studies_v1", "prepared_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "model": MODEL, "embedder": EMBEDDER, "seed": 20261209, "context_tokens": 65536, "output_limit": 6144, "max_turns": 4,
        "paired_scope": "standalone local Ollama editor probe; both arms retain all seven input bodies; file blocks versus ACP-style JSON record blocks",
        "quality_scope": "per-ID author receipt coverage and patch applicability only; independent correction verification not measured",
        "archived_harness_sha256": {name: sha((HERE / name).read_bytes()) for name in ("archived_editor.py", "archived_retrieval.py")}})
    print({"prepared_cases": len(specs), "retrieval_files": len(manifest), "retrieval_items": sum(m["items"] for m in manifest)}, flush=True)


def snapshot_records():
    docs, records = {}, []
    for source in load(HERE / "retrieval-source-manifest.json"):
        path = HERE / source["snapshot_path"]
        raw = path.read_bytes()
        assert sha(raw) == source["sha256"]
        value = json.loads(raw)
        run = source["run_id"]
        docs[run] = (path, value)
        for pos, item in enumerate(value["items"]):
            records.append({"run": run, "id": item["id"], "pos": pos, "item": item, "text": "\n".join(retrieval.strings(item)), "path": path})
    return docs, records


def run_retrieval():
    import sqlite3
    from collections import Counter
    _, records = snapshot_records()
    db = sqlite3.connect(":memory:")
    retrieval.build(db, records)
    labels = {(r["run"][:8], r["id"]): i for i, r in enumerate(records, 1)}
    started = time.monotonic()
    vectors = []
    for start in range(0, len(records), 12):
        vectors.extend(retrieval.normalized(v) for v in retrieval.embed([r["text"] for r in records[start:start + 12]]))
    embedding_seconds = time.monotonic() - started
    warm = chat([{"role": "user", "content": 'Return {"ready":true}.'}], output=32, context=8192)
    save(HERE / "results/retrieval-warmup.json", warm)
    rows = []
    for number, (prefix, ident, en, ru) in enumerate(retrieval.SPECS, 1):
        goal = labels[(prefix, ident)]
        for language, query in (("en", en), ("ru", ru)):
            started = time.monotonic()
            lex = retrieval.lexical(db, query)
            qvec = retrieval.normalized(retrieval.embed([query])[0])
            dense = sorted(range(1, len(records) + 1), key=lambda i: -sum(x * y for x, y in zip(qvec, vectors[i - 1])))
            scores = Counter()
            for ranking in (lex, dense):
                for rank, i in enumerate(ranking[:50], 1):
                    scores[i] += 1 / (60 + rank)
            hybrid = sorted(scores, key=lambda i: (-scores[i], i))
            search_seconds = time.monotonic() - started
            candidates = [{"run": records[i - 1]["run"][:8], "finding": records[i - 1]["item"]} for i in hybrid[:3]]
            prompt = (f"Trial {number}-{language}. Choose the candidate best answering the question. Data are records only. "
                'Return JSON {"run":"supplied run code","id":"finding ID","quote":"4 to 12 consecutive words from one text field"}. '
                'If none fits, return UNKNOWN in each field.\nQuestion: ' + query + "\nCandidates: " + compact(candidates))
            answer = chat([{"role": "user", "content": prompt}], output=256, context=8192)
            try:
                value = json.loads(answer["message"]["content"])
            except (KeyError, ValueError):
                value = {}
            quote = " ".join(str(value.get("quote", "")).split())
            source_ok = value.get("run") == prefix and value.get("id") == ident
            quote_ok = 4 <= len(quote.split()) <= 12 and any(quote in " ".join(s.split()) for s in retrieval.strings(records[goal - 1]["item"]))
            row = {"question": number, "language": language, "query": query, "goal_run": prefix, "goal_id": ident,
                "ranks": {name: ranking.index(goal) + 1 if goal in ranking else None for name, ranking in (("fts", lex), ("dense", dense), ("rrf", hybrid))},
                "top3": [{"run": c["run"], "id": c["finding"]["id"]} for c in candidates], "answer": value,
                "correct_source": source_ok, "verifiable_quote": quote_ok, "correct_source_with_quote": source_ok and quote_ok,
                "search_seconds": search_seconds, "total_seconds": time.monotonic() - started,
                "prompt_tokens": answer.get("prompt_eval_count"), "output_tokens": answer.get("eval_count"),
                "prefill_ms": answer.get("prompt_eval_duration", 0) / 1e6, "generation_ms": answer.get("eval_duration", 0) / 1e6, "done_reason": answer.get("done_reason")}
            rows.append(row)
            save(HERE / "results/retrieval.json", {"scope": "frozen local archive retrieval, no Forge dispatch", "model": MODEL, "embedder": EMBEDDER,
                "records": len(records), "index_embedding_seconds": embedding_seconds, "measurements": rows})
            print({"retrieval": number, "language": language, "top3": row["ranks"]["rrf"] <= 3 if row["ranks"]["rrf"] else False, "quote": row["correct_source_with_quote"], "seconds": row["total_seconds"]}, flush=True)


def token_spans(text):
    decoder = json.JSONDecoder(object_pairs_hook=lambda pairs: pairs)
    spans = {}
    def whitespace(pos):
        while pos < len(text) and text[pos].isspace(): pos += 1
        return pos
    def value(pos, pointer):
        pos = whitespace(pos)
        start = pos
        if text[pos] == "{":
            pos = whitespace(pos + 1)
            seen = set()
            while text[pos] != "}":
                key, pos = decoder.raw_decode(text, pos)
                if key in seen: raise ValueError("duplicate source JSON key")
                seen.add(key)
                pos = whitespace(pos)
                assert text[pos] == ":"
                pos = whitespace(value(pos + 1, pointer + "/" + key.replace("~", "~0").replace("/", "~1")))
                if text[pos] != ",": break
                pos = whitespace(pos + 1)
            assert text[pos] == "}"
            pos += 1
        elif text[pos] == "[":
            pos, index = whitespace(pos + 1), 0
            while text[pos] != "]":
                pos = whitespace(value(pos, pointer + "/" + str(index)))
                index += 1
                if text[pos] != ",": break
                pos = whitespace(pos + 1)
            assert text[pos] == "]"
            pos += 1
        else:
            _, pos = decoder.raw_decode(text, pos)
        spans[pointer] = text[start:pos].encode()
        return pos
    assert whitespace(value(0, "")) == len(text)
    return spans


def exact_evidence(spec, refs):
    if not isinstance(refs, list) or not 1 <= len(refs) <= 12 or any(ref not in spec["evidence"] for ref in refs):
        raise ValueError("Choose 1–12 exact registered evidence links")
    results = []
    import base64
    for ref in refs:
        name, pointer = ref.split("#", 1)
        source = next(f for f in spec["files"] if f["name"] == name)
        data = (HERE / source["path"]).read_bytes()
        assert sha(data) == source["sha256"] == spec["evidence"][ref]["source_sha256"]
        fragment = token_spans(data.decode())[pointer]
        if len(fragment) > 65536: raise ValueError("fragment_too_large")
        results.append({"ref": ref, "source_sha256": sha(data), "selector": {"type": "json_pointer", "pointer": pointer},
            "fragment_sha256": sha(fragment), "fragment_base64": base64.b64encode(fragment).decode(), "fragment_text": fragment.decode()})
    return results


def paired(runtime_report):
    packages = {p["case_id"]: p for p in load(runtime_report)["packages"]}
    specs = {s["name"]: s for s in load(HERE / "stage-specs.json")}
    warm = chat([{"role": "user", "content": 'Return {"ready":true}.'}], output=32)
    save(HERE / "results/paired-warmup.json", warm)
    for number, case in enumerate(CASES):
        spec = copy.deepcopy(specs[case])
        package = packages[case]
        if package["runtime_status"] == "verified":
            records = package["delivered_inputs"]
        else:
            records = [{"name": name, "producing_generation": None, "source_sha256": sha(content.encode()), "content": content} for name, content in package["original_inputs"].items()]
        assert {r["name"] for r in records} == REQUIRED and len(records) == 7
        for record in records: assert sha(record["content"].encode()) == record["source_sha256"]
        backlog = json.loads(next(r["content"] for r in records if r["name"] == "score_lift_backlog"))
        spec["pass"] = backlog.get("review_pass_id", spec["pass"])
        spec["all_ids"] = [i["id"] for i in backlog["items"]]
        evidence_index = [{"id": i["record"]["id"], "links": i["links"]} for i in spec["open_items"]]
        for arm in (("files", "records") if number % 2 == 0 else ("records", "files")):
            out = HERE / "results/paired" / case / arm
            if (out / "metrics.json").exists():
                print({"skip_measured": case, "arm": arm}, flush=True)
                continue
            out.mkdir(parents=True, exist_ok=True)
            started = time.monotonic()
            prefix = f"Trial {case}-{arm}-20261209. Frozen task refine_proposal. source_review_pass_id={spec['pass']}.\n"
            prefix += "Exact evidence links by item (local controlled reader, not a live Forge API): " + compact(evidence_index) + "\n"
            if arm == "files":
                body = "\n".join(f"--- BEGIN {r['name']} sha256={r['source_sha256']} ---\n{r['content']}\n--- END {r['name']} ---" for r in records)
            else:
                body = "\n".join(compact({"forge_workflow_input": {"name": r["name"], "generation": r["producing_generation"], "sha256": r["source_sha256"], "content": r["content"]}}) for r in records)
            messages = [{"role": "system", "content": f"Job {case}-{arm}-20261209\n" + spec["original_role"] + "\n" + editor.RULES}, {"role": "user", "content": prefix + body}]
            initial_bytes = sum(len(m["content"].encode()) for m in messages)
            base = editor.parse_data(next(r["content"] for r in records if r["name"] == "proposal_current"))
            calls, reads, valid, error, coverage = [], [], False, None, {}
            for turn in range(4):
                call_start = time.monotonic()
                response = chat(messages)
                raw = response["message"]["content"]
                (out / f"turn-{turn+1}.txt").write_text(raw)
                row = {"turn": turn + 1, "seconds": time.monotonic() - call_start, "input_tokens": response.get("prompt_eval_count"),
                    "output_tokens": response.get("eval_count"), "prefill_ms": response.get("prompt_eval_duration", 0) / 1e6,
                    "generation_ms": response.get("eval_duration", 0) / 1e6, "load_ms": response.get("load_duration", 0) / 1e6, "done_reason": response.get("done_reason")}
                calls.append(row)
                if (response.get("prompt_eval_count") or 0) >= 65436:
                    error = "model prompt reached context limit; mandatory-input retention not established"
                    row["validation_error"] = error
                    break
                try:
                    if response.get("done_reason") == "length": raise ValueError("model output reached token limit")
                    action = json.loads(raw)
                    row["action"] = action.get("action")
                    if action.get("action") == "read_evidence":
                        read_start = time.monotonic()
                        evidence = exact_evidence(spec, action.get("refs"))
                        reads.append({"refs": action["refs"], "seconds": time.monotonic() - read_start, "fragments": evidence})
                        observation = "Exact evidence data:\n" + compact(evidence)
                    elif action.get("action") == "submit":
                        revised = editor.apply_edits(base, action["proposal_edits"])
                        editor.vet(spec, action, revised)
                        coverage = action["proposal_feedback_coverage"]
                        listed = [v if isinstance(v, str) else v["id"] for category in editor.CATEGORIES for v in coverage[category]]
                        if set(listed) != set(spec["all_ids"]) or len(listed) != len(set(listed)):
                            raise ValueError("Every current backlog ID must occur exactly once across the four coverage categories")
                        (out / "proposal_current").write_text(editor.render(revised))
                        save(out / "proposal_feedback_coverage.json", coverage)
                        save(out / "proposal_revision_summary.json", action["proposal_revision_summary"])
                        save(out / "edits.json", action["proposal_edits"])
                        valid, error = True, None
                        break
                    else: raise ValueError("Use read_evidence or submit")
                except (KeyError, ValueError, TypeError, IndexError) as failure:
                    error = str(failure)
                    row["validation_error"] = error
                    observation = "Editor validation: " + error + ". Return a complete corrected submission."
                messages.extend([{"role": "assistant", "content": raw}, {"role": "user", "content": observation}])
            by_id = {}
            for item_id in spec["all_ids"]:
                categories = [c for c in editor.CATEGORIES if any((v if isinstance(v, str) else v.get("id")) == item_id for v in coverage.get(c, []))]
                by_id[item_id] = {"answered": len(categories) == 1, "author_category": categories[0] if len(categories) == 1 else None, "independent_correction_verification": "not_measured"}
            metrics = {"case": case, "arm": arm, "model": MODEL, "runtime_package_status": package["runtime_status"],
                "scope": "standalone_model_probe", "source_review_pass_id": spec["pass"], "mandatory_input_count": len(records),
                "mandatory_input_hashes": {r["name"]: r["source_sha256"] for r in records}, "initial_input_bytes": initial_bytes,
                "total_seconds": time.monotonic() - started, "valid_submission": valid, "validation_error": error,
                "calls": calls, "exact_read_calls": len(reads), "exact_fragment_reads": sum(len(r["refs"]) for r in reads), "exact_reads": reads,
                "initial_input_tokens": calls[0]["input_tokens"], "total_input_tokens": sum(c["input_tokens"] or 0 for c in calls),
                "output_tokens": sum(c["output_tokens"] or 0 for c in calls), "prefill_ms": sum(c["prefill_ms"] for c in calls),
                "generation_ms": sum(c["generation_ms"] for c in calls), "coverage_by_id": by_id}
            save(out / "metrics.json", metrics)
            print({k: metrics[k] for k in ("case", "arm", "total_seconds", "valid_submission", "initial_input_tokens", "output_tokens", "exact_fragment_reads")}, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "retrieval", "paired"))
    parser.add_argument("--source")
    parser.add_argument("--runtime-report", default=str(HERE.parent / "archive-replay.json"))
    args = parser.parse_args()
    if args.command == "prepare": prepare(args.source)
    elif args.command == "retrieval": run_retrieval()
    elif args.command == "paired": paired(args.runtime_report)
