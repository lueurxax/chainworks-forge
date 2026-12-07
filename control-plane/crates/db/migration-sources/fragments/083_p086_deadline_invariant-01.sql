  WHERE mode = 'provider_session_resurrection'
    AND status IN (
      'accepted',
      'queued',
      'starting',
      'running',
      'preflight_passed',
      'prompt_sent',
      'observing',
      'worktree_observed',
      'needs_continuation_reconciliation',
      'finalizing',
      'cancelling'
    );
