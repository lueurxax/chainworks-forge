-- Earlier rows prove only that the leader was observed. They do not prove
-- that detached descendants carried a recoverable kernel identity.
ALTER TABLE workflow_proposal_provider_processes
    ADD COLUMN sandbox_lifetime TEXT
    CHECK(sandbox_lifetime IS NULL OR
          (process_kind='subprocess' AND sandbox_lifetime='seatbelt_label_v1'));
