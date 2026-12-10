-- Immutable scope plans and item revisions preserve source and criterion links.
CREATE TABLE review_item_revisions (
    run_id TEXT NOT NULL REFERENCES runs(id),
    source_review_pass_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    item_revision INTEGER NOT NULL CHECK (item_revision > 0),
    payload_json TEXT NOT NULL,
    PRIMARY KEY (run_id, source_review_pass_id, item_id, item_revision)
) WITHOUT ROWID;

CREATE TABLE review_scope_plans (
    run_id TEXT NOT NULL REFERENCES runs(id),
    source_review_pass_id TEXT NOT NULL,
    review_pass_id TEXT NOT NULL,
    proposal_generation INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    PRIMARY KEY (run_id, source_review_pass_id, review_pass_id)
) WITHOUT ROWID;

CREATE TABLE review_context_heads (
    run_id TEXT NOT NULL,
    source_review_pass_id TEXT NOT NULL,
    review_pass_id TEXT NOT NULL,
    PRIMARY KEY (run_id, source_review_pass_id),
    FOREIGN KEY (run_id,source_review_pass_id,review_pass_id)
        REFERENCES review_scope_plans(run_id,source_review_pass_id,review_pass_id)
) WITHOUT ROWID;

CREATE TABLE review_criterion_assignments (
    run_id TEXT NOT NULL,
    source_review_pass_id TEXT NOT NULL,
    review_pass_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    item_revision INTEGER NOT NULL,
    criterion_id TEXT NOT NULL,
    owner_key TEXT NOT NULL,
    issuer_json TEXT NOT NULL,
    PRIMARY KEY (run_id,source_review_pass_id,review_pass_id,item_id,item_revision,criterion_id,owner_key),
    FOREIGN KEY (run_id,source_review_pass_id,review_pass_id)
        REFERENCES review_scope_plans(run_id,source_review_pass_id,review_pass_id),
    FOREIGN KEY (run_id,source_review_pass_id,item_id,item_revision)
        REFERENCES review_item_revisions(run_id,source_review_pass_id,item_id,item_revision)
) WITHOUT ROWID;

CREATE TABLE review_item_decisions (
    run_id TEXT NOT NULL,
    issuer_key TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    source_review_pass_id TEXT NOT NULL,
    review_pass_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    item_revision INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    publication_json TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    PRIMARY KEY (run_id,issuer_key,decision_id),
    FOREIGN KEY (run_id,source_review_pass_id,review_pass_id)
        REFERENCES review_scope_plans(run_id,source_review_pass_id,review_pass_id)
) WITHOUT ROWID;

CREATE TABLE review_decision_heads (
    run_id TEXT NOT NULL,
    source_review_pass_id TEXT NOT NULL,
    review_pass_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    item_revision INTEGER NOT NULL,
    issuer_key TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    PRIMARY KEY (run_id,source_review_pass_id,review_pass_id,item_id,item_revision,issuer_key),
    FOREIGN KEY (run_id,issuer_key,decision_id)
        REFERENCES review_item_decisions(run_id,issuer_key,decision_id)
) WITHOUT ROWID;

-- Carries only the last decisive current state across proposal revisions.
CREATE TABLE review_item_last_states (
    run_id TEXT NOT NULL,
    source_review_pass_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    item_revision INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('verified','open')),
    PRIMARY KEY (run_id,source_review_pass_id,item_id,item_revision)
) WITHOUT ROWID;

CREATE TABLE review_item_events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL,
    source_review_pass_id TEXT NOT NULL,
    review_pass_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    item_revision INTEGER NOT NULL,
    issuer_key TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    proposal_json TEXT NOT NULL,
    previous_status TEXT NOT NULL,
    status TEXT NOT NULL,
    reopened INTEGER NOT NULL CHECK (reopened IN (0,1)),
    UNIQUE (run_id,issuer_key,decision_id),
    FOREIGN KEY (run_id,issuer_key,decision_id)
        REFERENCES review_item_decisions(run_id,issuer_key,decision_id)
);

CREATE TABLE review_author_answers (
    run_id TEXT NOT NULL REFERENCES runs(id),
    source_review_pass_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    PRIMARY KEY (run_id,source_review_pass_id,item_id)
) WITHOUT ROWID;
