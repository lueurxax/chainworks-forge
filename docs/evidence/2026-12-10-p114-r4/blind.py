"""Blind assessment with the unchanged V5 rubric and literal-evidence validator."""
import json
import re
from collections import Counter
from pathlib import Path

SYSTEM = """Independently grade one opaque proposal revision against the supplied unchanged original
inputs, raw evidence, original current-pass rubric IDs and grading rules. Score every ID exactly
once. Full means every material requirement is demonstrably met in operative clauses with no
contradiction. An output field or claimed closure alone is zero substantive credit. A design
requirement and proof it already ran are distinct. Read the proposal, summary and coverage for
real contradictions, preservation of earlier obligations, and unsupported claims. Trace external
wait owners and prerequisites, including when a string ID inherits the original immutable row.
Choose the most applicable candidate evidence handles. These resolve to literal quotes at JSON
Pointers. A handle may show the surrounding content when a necessary clause is absent. Use the
provided exact issue IDs, evidence handles and verdicts. Return only the specified JSON."""


def string_fields(value, path=""):
    if isinstance(value, dict):
        for key, child in value.items():
            key = key.replace("~", "~0").replace("/", "~1")
            yield from string_fields(child, path + "/" + key)
    elif isinstance(value, list):
        for index, child in enumerate(value):
            yield from string_fields(child, path + "/" + str(index))
    elif isinstance(value, str) and value.strip():
        for segment in re.split(r"\n+|(?<=[.!?])\s+", value):
            if segment.strip():
                yield path, segment.strip()[:360]


def lexical(text):
    return {word for word in re.findall(r"[\w]{4,}", text.casefold())
            if word not in {"with", "each", "when", "from", "before", "after", "this", "should", "must",
                            "does", "both", "через", "должен", "должны", "этого", "перед"}}


def catalog(packet):
    candidates = []
    for output, value in packet["candidate"].items():
        for path, quote in string_fields(value):
            candidates.append((output,path,quote,lexical(path.replace("_"," ") + " " + quote)))
    proposed = {}
    evidence = {}
    keys = {}
    item_counts = Counter(word for item in candidates for word in item[3])

    def handle(item):
        output, path, quote, _ = item
        key = (output,path,quote)
        if key not in keys:
            number = f"q{len(keys)+1:03}"
            keys[key] = number
            evidence[number] = {"output":output,"pointer":path,"quote":quote}
        return keys[key]

    for issue_id, rubric in packet["rubric"].items():
        words = lexical(issue_id + " " + " ".join(rubric["must_cover"]))
        def rank(item):
            matched = words & item[3]
            return sum(1 / (1 + item_counts[word] ** 0.6) for word in matched)
        ranked = sorted(candidates, key=rank, reverse=True)
        proposed[issue_id] = [handle(item) for item in ranked[:16]]
    cross = []
    for output in packet["candidate"]:
        chosen = [item for item in candidates
                  if item[0] == output and item[1] in ("/proposal_revision_id","/source_review_pass_id")]
        cross.extend(handle(item) for item in chosen)
    if {evidence[key]["output"] for key in cross} != set(packet["candidate"]):
        raise ValueError("cross-output evidence requires revision or pass in every output")
    return proposed, evidence, cross


def descriptor(verdicts, handles=None):
    properties = {"verdict":{"type":"string","enum":verdicts},"rationale":{"type":"string","minLength":1}}
    if handles:
        properties["evidence_handles"] = {"type":"array","items":{"type":"string","enum":handles},
                                          "minItems":1,"maxItems":4}
    return {"type":"object","properties":properties,"required":list(properties),"additionalProperties":False}


def schema_for(choices, cross):
    grades = {}
    for key, handles in choices.items():
        grades[key] = descriptor(["full","partial","unresolved"], handles)
    properties = {
        "grades":{"type":"object","properties":grades,"required":list(grades),"additionalProperties":False},
        "cross_output_consistency":descriptor(["consistent","inconsistent","uncertain"]),
        "external_wait_preservation":descriptor(["preserved","lost","not_applicable","uncertain"]),
        "fidelity":descriptor(["preserved","regressed","uncertain"]),
    }
    return {"type":"object","properties":properties,"required":list(properties),"additionalProperties":False}


def expand(repo, packet, selection, choices, quotes, cross):
    required = {"grades","cross_output_consistency","external_wait_preservation","fidelity"}
    if not isinstance(selection, dict) or set(selection) != required or set(selection["grades"]) != set(choices):
        raise ValueError("all exact original rubric IDs and three guardrail verdicts are required")
    grades = []
    for key, row in selection["grades"].items():
        handles = row["evidence_handles"]
        if not isinstance(handles,list) or not handles or len(handles) > 4 or len(set(handles)) != len(handles):
            raise ValueError("each issue requires one to four distinct evidence handles")
        if not set(handles) <= set(choices[key]):
            raise ValueError("unknown issue evidence handle")
        grades.append({"id":key,"grade":row["verdict"],"rationale":row["rationale"],
                       "evidence":[quotes[handle] for handle in handles]})
    assessment = {key:dict(selection[key]) for key in required - {"grades"}}
    assessment["reviewed_outputs"] = list(repo.NAMES)
    assessment["grades"] = grades
    assessment["cross_output_consistency"]["evidence"] = [quotes[key] for key in cross]
    errors = repo.v5.grade_issues(packet, assessment)
    if errors:
        raise ValueError("; ".join(errors))
    return assessment


def evaluate(repo, work, maximum):
    protocol = repo.pinned(work)
    if repo.model_probe()["version"] != protocol["ollama_version"]:
        raise RuntimeError("local model runtime version changed")
    ordered = sorted(work.glob("blind/*/packet.json"))
    if len(ordered) != len(protocol["cases"]) * len(repo.MODES):
        raise RuntimeError("finish all registered arms before the blinded assessment")
    completed = 0
    known = {}
    for path in ordered:
        if completed >= maximum or (work / "pause-grading").exists():
            break
        label = path.parent.name
        folder = work / "blind-evaluation" / label
        packet_hash = repo.file_sha(path)
        result_path = folder / "result.json"
        if result_path.exists():
            result = repo.load(result_path)
            if result["packet_sha256"] != packet_hash:
                raise RuntimeError("completed assessment packet changed")
            if result["status"] == "assessed":
                known[packet_hash] = (label,result)
            continue
        folder.mkdir(parents=True,exist_ok=False)
        packet = repo.load(path)
        calculated = repo.sha(repo.compact(packet["rubric"]))
        rules = repo.sha(repo.compact(packet["grading_rules"]))
        if not any(row["rubric_sha256"] == calculated and row["grading_rules_sha256"] == rules
                   for row in protocol["cases"]):
            raise RuntimeError("blind rubric or grading rules changed")
        choices, quotes, cross = catalog(packet)
        if packet_hash in known:
            previous_label, previous = known[packet_hash]
            repo.durable(result_path, {**previous,"label":label,"identical_packet_label":previous_label,
                                       "grader_seconds":0.0,"model":{"calls":0,"seconds":0.0}})
            completed += 1
            continue
        started = repo.stamps()
        schema = schema_for(choices,cross)
        user = {"blinded_packet":repo.v5.grader_view(packet),"issue_evidence_handles":choices,
                "candidate_evidence_dictionary":quotes}
        repo.durable(folder / "blind-input.json", user)
        messages = [{"role":"system","content":SYSTEM},
                    {"role":"user","content":repo.compact(user).decode()}]
        errors, assessment, chosen = [], None, None
        for attempt in range(1,repo.MAX_GRADE+1):
            try:
                chosen = repo.infer(folder / f"grade-{attempt}", messages, repo.GRADE_SEED, schema)
                assessment = expand(repo, packet, chosen, choices, quotes, cross)
                break
            except (ValueError,TypeError,KeyError,IndexError) as error:
                errors.append(str(error)[:1500])
                messages.append({"role":"user","content":"Reassess the exact same candidate and rubric using every supplied key. Choose registered evidence handles. Preserve your substantive judgment."})
        result = {"label":label,"status":"assessed" if assessment else "invalid_grader_response",
                  "packet_sha256":packet_hash,"assessment":assessment,"raw_selection":chosen,
                  "errors":errors,"grader_seconds":repo.elapsed(started)["seconds"],"model":repo.accounting(folder)}
        if assessment:
            known[packet_hash] = (label, result)
        repo.durable(result_path,result)
        print("BLIND",label,result["status"],round(result["grader_seconds"],2),flush=True)
        completed += 1


def summarize(repo, work):
    protocol = repo.pinned(work)
    labels = repo.load(work / "blind-map.private.json")
    if repo.sha(repo.compact(labels)) != protocol["blind_label_map_sha256"]:
        raise RuntimeError("blind mapping changed")
    rows = []
    for case in protocol["cases"]:
        for arm in case["order"]:
            label = labels[case["case"]][arm]
            folder = work / "trials" / case["case"] / arm
            result = folder / "result.json"
            if not result.exists():
                continue
            row = repo.load(result)
            if row["start_sha256"] != case["three_initial_output_sha256"]:
                raise RuntimeError("trial started from different output bytes")
            if row["model"] != repo.accounting(folder):
                raise RuntimeError("trial HTTP receipts changed")
            packet_path = work / "blind" / label / "packet.json"
            packet = repo.load(packet_path)
            if row["candidate_packet_sha256"] != repo.file_sha(packet_path):
                raise RuntimeError("trial candidate packet changed")
            grade_path = work / "blind-evaluation" / label / "result.json"
            a = repo.load(grade_path) if grade_path.exists() else {}
            assessment = a.get("assessment")
            if assessment:
                if repo.v5.grade_issues(packet, assessment) or a["packet_sha256"] != repo.file_sha(packet_path):
                    raise RuntimeError("assessment evidence does not reproduce")
                row["full_ids"] = sorted(e["id"] for e in assessment["grades"] if e["grade"] == "full")
                row["grade_counts"] = dict(Counter(e["grade"] for e in assessment["grades"]))
                row["guardrails"] = {key:assessment[key]["verdict"] for key in
                    ("cross_output_consistency","external_wait_preservation","fidelity")}
            row["assessment_state"] = a.get("status", "pending")
            row["assessment_seconds"] = a.get("grader_seconds")
            row["assessment_calls"] = a.get("model", {}).get("calls")
            row["assessment_sha256"] = repo.file_sha(grade_path) if a else None
            checks = [path for path in folder.glob("native*/native-receipt.json")
                      if repo.file_sha(path) == row["native_receipt_sha256"]]
            if len(checks) != 1:
                raise RuntimeError("authoritative native receipt changed")
            for key in ("rejected_responses","review_validation_errors"):
                row[key + "_count"] = len(row[key])
                row[key + "_sha256"] = repo.sha(repo.compact(row.pop(key)))
            rows.append(row)
    paired = []
    for case in protocol["cases"]:
        arms = {row["mode"]:row for row in rows if row["case"] == case["case"]}
        if repo.LINKS not in arms or repo.TARGETED not in arms:
            continue
        control, repair = arms[repo.LINKS], arms[repo.TARGETED]
        graded = all(row["assessment_state"] == "assessed" for row in [control,repair])
        repair_full, link_full = (set(repair.get("full_ids", [])), set(control.get("full_ids", [])))
        paired.append({"case":case["case"],"group":case["group"],"graded":graded,
                       "repair_extra_full":sorted(repair_full-link_full) if graded else None,
                       "repair_lost_full":sorted(link_full-repair_full) if graded else None,
                       "repair_seconds":repair["charged_seconds"],"links_seconds":control["charged_seconds"],
                       "repair_published":repair["accepted"],"links_published":control["accepted"]})
    expected = len(protocol["cases"]) * len(repo.MODES)
    complete = len(rows) == expected
    grades_complete = complete and all(row["assessment_state"] == "assessed" for row in rows)
    primary = [row for row in paired if row["group"] == "primary"]
    totals = {mode:sum(row["charged_seconds"] for row in rows if row["group"] == "primary" and row["mode"] == mode)
              for mode in repo.MODES}
    result = {"study_status":"complete" if grades_complete else "incomplete","rollout":"HOLD",
              "protocol_sha256":repo.file_sha(work / "protocol.json"),"expected_arms":expected,
              "completed_arms":len(rows),"valid_blind_assessments":sum(row["assessment_state"] == "assessed" for row in rows),
              "offline_grading_calls":sum(row["assessment_calls"] or 0 for row in rows),
              "offline_grading_seconds":sum(row["assessment_seconds"] or 0 for row in rows),
              "primary_charged_seconds":totals, "paired_targeted_vs_links":paired,
              "primary_additional_full":sum(len(row["repair_extra_full"] or []) for row in primary) if grades_complete else None,
              "primary_lost_full":sum(len(row["repair_lost_full"] or []) for row in primary) if grades_complete else None,
              "primary_targeted_less_time":totals[repo.TARGETED] < totals[repo.LINKS] if len(primary)==3 else None,
              "checker_engineering":repo.load(work / "engineering.json") if (work / "engineering.json").exists() else
                  {"historical":"unknown","r4_checker_specific":"unknown; no time log supplied"},
              "author_and_native_results":rows}
    repo.durable(work / "summary.json", result)
    repo.durable(repo.HERE / "model-study-summary.json", result)
    print(json.dumps({key:value for key,value in result.items() if key != "author_and_native_results"}, indent=2),flush=True)


def self_test(repo):
    from tempfile import TemporaryDirectory
    for name in repo.CASES:
        case = repo.load(repo.V5 / "cases" / name / "seed.json")
        raw = repo.source_files(case)
        all_refs = list(case["source"]["evidence"])
        for start in range(0,len(all_refs),12):
            repo.links_read(case, raw, all_refs[start:start+12])
        packet = {
            "source_inputs":{key:raw[key] for key in ("idea_brief","proposal_current")},
            "source_reviews":case["source"]["evidence"],"source_backlog":case["backlog"],
            "candidate":{key:json.loads(body) for key,body in case["outputs"].items()},
            "rubric":case["rubric"],"grading_rules":case["grading_rules"],
        }
        choices, quotes, cross = catalog(packet)
        values = {"grades":{key:{"verdict":"partial","rationale":"Fixture-only answer.","evidence_handles":[handles[0]]}
                             for key,handles in choices.items()},
                  "cross_output_consistency":{"verdict":"consistent","rationale":"Fixture only."},
                  "external_wait_preservation":{"verdict":"preserved","rationale":"Fixture only."},
                  "fidelity":{"verdict":"preserved","rationale":"Fixture only."}}
        expand(repo, packet, values, choices, quotes, cross)
        values["grades"][next(iter(choices))]["evidence_handles"] = ["hallucinated"]
        try:
            expand(repo, packet, values, choices, quotes, cross)
        except ValueError:
            pass
        else:
            raise RuntimeError("unsupported evidence was accepted")
    with TemporaryDirectory() as temp:
        dest = Path(temp) / "existing-send"
        dest.mkdir()
        repo.durable(dest / "send-reserved.json", {"outcome":"unknown"})
        try:
            repo.infer(dest, [], 913)
        except FileExistsError:
            pass
        else:
            raise RuntimeError("unknown send can be resent")
    print("PASS six frozen source/rubric/quote fixtures and unknown-send non-reuse")
