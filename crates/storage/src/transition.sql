UPDATE items SET
    state = :to,
    updated_at = :at,
    local_sha256 = coalesce(local_sha256, :local_sha256),
    remote_path = CASE WHEN :to = 'queued' THEN coalesce(:remote_path, remote_path) ELSE remote_path END,
    executor = CASE :to WHEN 'queued' THEN NULL WHEN 'transferring' THEN :executor ELSE executor END,
    attempt = CASE
        WHEN :to = 'queued' AND :from = 'failed' THEN 0
        WHEN :to = 'queued' AND (
            :from = 'verifying' OR (
                :from = 'interrupted' AND last_error_kind NOT IN ('auth_required', 'storage_full', 'conflict')
            )
        ) THEN attempt + 1
        ELSE attempt
    END,
    temp_path = CASE :to WHEN 'queued' THEN NULL WHEN 'transferring' THEN :temp_path ELSE temp_path END,
    external_job_id = CASE :to
        WHEN 'queued' THEN NULL WHEN 'transferring' THEN :external_job_id ELSE external_job_id
    END,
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
    last_error_kind = :last_error_kind,
    last_error_message = :last_error_message,
    next_attempt_at = CASE
        WHEN :to = 'queued' THEN coalesce(:next_attempt_at, next_attempt_at)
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
