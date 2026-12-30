# P118 operator comparison protocol

Status: **Protocol only; no human results collected.**

[P118](../118-human-presentation-operator-study-and-retention-policy.md) owns this study. The [saved approval material](../../reference/immutable-human-approval-presentations.md) is in use and does not wait for its results.

Purpose: compare the earlier approval screen with the saved text on three points: recognizing the version, understanding evidence and consequences, and remembering them after one week. How fast Forge answers a command or finishes a workflow is measured separately.

## Before the session

1. Fix comparable scenarios with known proposal versions, risks, source references and consequences. Keep the answer key apart from the material shown to participants.
2. Record both UI builds, the store ID, the version IDs, the bundle hashes and the scenario IDs. Open and verify each saved version before showing it.
3. Give participants opposite presentation orders. Alternate the order or record the random seed. Use comparable questions. An answer in the first scenario must not give away one in the second.
4. Record the planned sample size and the owner's accuracy limit before looking at results. P118 sets no numeric threshold. Do not choose one after the session.

## Questions and timing

Ask each participant to name the proposal version, the evidence for a stated risk and the consequence of approval. Record whether each answer matches the answer key.

Measure these intervals separately:

- waiting for the material before it opens;
- from opening to the first correct answer;
- from sending the decision to Forge's answer;
- from sending the decision to the visible result of the approved operation.

After one week, repeat the questions about evidence and version. Open the same saved version from the store and check that its bundle hash is unchanged. Do not render the material again.

Keep the store until the repeat is done. A disposable test store is deleted with its gate, so do not use one for the study.

## Result record

For each trial, record:

- pseudonymous participant ID, order group, format and scenario ID;
- version ID, proposal hash and bundle hash;
- opening time and the time of the first correct answer, or that there was none;
- correctness for each question;
- request ID, answer time and operation result time;
- date and results of the repeat.

Opening or verifying material does not show that a person understood it.

Publish the number of participants and trials, the interval definitions, exclusions, accuracy and timing by format, and the one-week results. Report a gain in speed only together with the accuracy limit set before the session. Timings of automated replays are not results of this study.

## Research decision

The product owner records conclusions about other formats and retention from the published comparison. Today Forge shows selectable text and keeps the material with its decision, without automatic deletion. The study does not switch any behaviour on or off. Software tests check bytes and the link between decision and version. They do not replace answers from participants.
