UPDATE items SET
    state = :to,
    updated_at = :at,
    claim_generation = claim_generation + CASE WHEN :to IN ('transferring', 'verifying') THEN 1 ELSE 0 END,
    source_size = coalesce(:source_size, source_size),
    source_mtime = coalesce(:source_mtime, source_mtime),
    needs_rescan = CASE
        WHEN :to = 'failed' AND :last_error_kind = 'source_changed' AND source_kind = 'file' THEN 1
        WHEN :to = 'queued' THEN 0 ELSE needs_rescan
    END,
    rescan_due_at = CASE
        WHEN :to = 'failed' AND :last_error_kind = 'source_changed' AND source_kind = 'file'
            THEN coalesce(:rescan_due_at, :at)
        WHEN :to IN ('queued', 'cancelled') THEN NULL ELSE rescan_due_at
    END,
    rescan_failures = CASE WHEN :to = 'verified' THEN 0
        ELSE coalesce(:rescan_failures, rescan_failures) END,
    final_write_pending = CASE
        WHEN :to IN ('queued', 'uploaded', 'failed', 'cancelled') OR :last_error_kind = 'conflict' THEN 0
        ELSE final_write_pending
    END,
    quarantine_intent_path = CASE
        WHEN :to IN ('queued', 'failed', 'verified') THEN NULL ELSE quarantine_intent_path END,
    cleanup_failures = CASE WHEN :to = 'queued' THEN 0 ELSE cleanup_failures END,
    local_sha256 = coalesce(local_sha256, :local_sha256),
    remote_path = CASE WHEN :to = 'queued' THEN coalesce(:remote_path, remote_path) ELSE remote_path END,
    original_remote_path = CASE
        -- A retried item can run out of suffixes and get a name of its own.
        WHEN :to = 'queued' AND :from IN ('failed', 'cancelled') AND :original_remote_path IS NOT NULL
            THEN :original_remote_path
        WHEN :to = 'queued' THEN coalesce(original_remote_path, :original_remote_path, :remote_path) ELSE original_remote_path END,
    conflict_index = CASE WHEN :to = 'queued' THEN coalesce(:conflict_index, conflict_index) ELSE conflict_index END,
    executor = CASE :to WHEN 'queued' THEN NULL WHEN 'transferring' THEN :executor ELSE executor END,
    attempt = CASE
        WHEN :charge_integrity_attempt THEN attempt + 1
        WHEN :to = 'queued' AND :from IN ('failed', 'cancelled') THEN 0
        WHEN :to = 'queued' AND (
            (:from = 'verifying' AND quarantine_intent_path IS NULL AND :last_error_kind IS NOT 'conflict') OR (
                :from = 'interrupted' AND last_error_kind NOT IN ('auth_required', 'storage_full', 'conflict', 'cancelled')
            )
        ) THEN attempt + 1
        WHEN :from = 'verifying' AND :to = 'uploaded' AND :last_error_kind = 'transient' AND quarantine_intent_path IS NULL THEN attempt + 1
        ELSE attempt
    END,
    temp_path = CASE :to WHEN 'queued' THEN NULL WHEN 'transferring' THEN :temp_path ELSE temp_path END,
    temp_etag = CASE WHEN :to IN ('queued', 'transferring') THEN NULL ELSE temp_etag END,
    external_job_id = CASE :to
        WHEN 'queued' THEN NULL WHEN 'transferring' THEN :external_job_id ELSE external_job_id
    END,
    external_submitted = 0,
    owned_remote = CASE
        WHEN :to = 'queued' THEN 0
        WHEN :from = 'transferring' AND :to = 'uploaded' THEN 1
        ELSE owned_remote
    END,
    etag = CASE
        WHEN :to = 'queued' THEN NULL
        WHEN :from = 'transferring' AND :to = 'uploaded' THEN :etag
        WHEN :from = 'queued' AND :to = 'verifying' THEN :etag
        ELSE etag
    END,
    final_etag = CASE
        WHEN :to = 'queued' THEN NULL
        WHEN :from = 'transferring' AND :to = 'uploaded' THEN :final_etag
        ELSE final_etag
    END,
    orphaned_corrupt_path = coalesce(:orphaned_corrupt_path, orphaned_corrupt_path),
    last_error_kind = :last_error_kind,
    last_error_message = :last_error_message,
    next_attempt_at = CASE
        WHEN :to = 'queued' AND :from = 'interrupted' THEN coalesce(:next_attempt_at, next_attempt_at)
        WHEN :to IN ('failed', 'cancelled') AND temp_path IS NOT NULL THEN coalesce(:next_attempt_at, :at)
        ELSE :next_attempt_at
    END,
    claimed_at = CASE :to WHEN 'queued' THEN NULL WHEN 'transferring' THEN :at ELSE claimed_at END,
    uploaded_at = CASE
        WHEN :to = 'queued' THEN NULL
        WHEN :to = 'uploaded' OR (:from = 'queued' AND :to = 'verifying')
            THEN coalesce(uploaded_at, :at)
        ELSE uploaded_at
    END,
    verified_at = CASE WHEN :to = 'verified' THEN :at ELSE NULL END,
    verified_sha256 = :verified_sha256
WHERE id = :id AND state = :from
    AND (:expected_generation IS NULL OR (claim_generation = :expected_generation AND external_job_id IS :expected_job))
