ALTER TABLE review_context_admission ADD COLUMN gate_attestation_json TEXT;

CREATE TABLE review_context_gate_attestations (
    attestation_id TEXT PRIMARY KEY,
    receipt_sha256 TEXT NOT NULL CHECK (length(receipt_sha256)=64),
    receipt_json TEXT NOT NULL,
    expected_revision INTEGER NOT NULL CHECK (expected_revision>=0),
    accepted_revision INTEGER NOT NULL CHECK (accepted_revision=expected_revision+1)
) WITHOUT ROWID;
CREATE TRIGGER review_context_gate_attestation_no_update BEFORE UPDATE ON review_context_gate_attestations
BEGIN SELECT RAISE(ABORT,'gate attestation is immutable'); END;
CREATE TRIGGER review_context_gate_attestation_no_delete BEFORE DELETE ON review_context_gate_attestations
BEGIN SELECT RAISE(ABORT,'gate attestation is immutable'); END;
