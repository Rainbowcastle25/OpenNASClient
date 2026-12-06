# Gate B integration suite

Run the full suite against a fresh Apache fixture, twice for gate verification. Tear down the container after collecting the results.

```bash
scripts/webdav-test-env.sh test
scripts/webdav-test-env.sh test
scripts/webdav-test-env.sh down
```

The fixture uses synthetic files and credentials over HTTPS on loopback. The backup transport and the independent reqwest client both trust the fixture CA. The raw client uses WebDAV listings and streams the bytes of each remote file into SHA-256, independently of the engine. Successful backups also compare the raw GET bytes to the source files and verify the stored local and read-back hashes. The corpus for items 3–5 shares one upload so all three tests can check the same six files within the 64 MiB fixture.

| Gate B item | Test |
| --- | --- |
| 1. Health PROPFIND | `server_health_propfind_succeeds` |
| 2. Pinned generator hashes for all six sizes | `deterministic_file_hashes_are_pinned` |
| 3. Authenticate, queue, upload and verify the size, directory and Unicode corpus | `authenticates_queues_uploads_and_verifies_every_size_and_unicode_spelling` |
| 4. Reopen SQLite and inspect the persisted Verified records | `reopened_store_reports_all_verified_hashes` |
| 5. Restore byte and hash equality, skip identical files and suffix conflicts | `restore_matches_every_byte_and_hash_then_skips_equal_and_suffixes_different` |
| 6. Preserve unrelated and other-user files | `unrelated_and_other_user_raw_snapshots_remain_identical` |
| 7a. Same filename with different bytes | `distinct_bytes_with_duplicate_filenames_are_preserved` |
| 7b. Repeat enqueue, distinct relative paths, and an identical destination | `identical_input_is_idempotent_and_existing_destination_is_reused` |
| 7c. 401 pauses with no attempt charge and resumes with corrected credentials | `bad_credentials_pause_without_charging_then_resume_after_reopen` |
| 7d. Reset after a fixed number of PUT bytes, retry and sweep a proven partial object | `transfer::r3_5_reset_mid_put_retries_once_and_sweep_leaves_no_partial_upload` |
| 7e(i). Corrupt PUT, quarantine and verify the re-upload | `transfer::corrupt_put_is_quarantined_with_a_strong_validator_and_reuploaded` |
| 7e(ii). Corrupt only the verify GET and retain the intact copy | `transfer::corrupt_verify_get_quarantines_an_intact_copy_and_restores_a_verified_final` |
| 7f. SIGKILL after PUT, after MOVE, and during verify | `crash::sigkill_after_temp_put_retries_the_upload_and_cleans_the_temp`, `crash::sigkill_after_move_recovers_committed_bytes_without_reuploading`, `crash::sigkill_during_verify_resets_verification_without_reuploading` |
| 7f. Lose a successful MOVE response | `crash::lost_successful_move_response_verifies_existing_bytes_without_reuploading` |
| 7g. Exhaust the actual tmpfs, observe 507, clean a proven partial while paused, free space and resume | `r3_2_real_tmpfs_exhaustion_cleans_the_partial_before_resume` |
| 7h(i). Validate malformed and foreign hrefs during listing and restore | `paths::malformed_and_foreign_propfind_hrefs_are_omitted_from_listing_and_restore` |
| 7h(ii). Refuse a destination symlink and preserve its target | `paths::restore_refuses_a_preplanted_destination_symlink` |
| 7h(iii). Refuse source traversal and symlinks | `paths::enqueue_refuses_parent_traversal_and_source_symlinks` |
| 7i. Same device folder from separate stores, conflict suffixes and scoped sweeps | `concurrency::concurrent_stores_use_suffixes_and_neither_sweep_touches_the_other_live_temp` |
| 7i. Foreign destination appears between PUT and MOVE | `concurrency::foreign_destination_created_after_put_survives_move_and_forces_suffix` |

The proxy signs a separate loopback leaf with the fixture CA. Rules are keyed by method, path glob and request occurrence. Apache issues weak ETags for fresh files, so the corruption tests backdate their own fixture temp files before the final MOVE. Apache then supplies the strong ETag, and the tests check that quarantine sends that exact value in the HTTP precondition. A separate test exercises the proxy's synthetic status rule. [Fault proxy](../../tests/integration/src/fault_proxy.rs)

The crash process signals over stdout after the real temp PUT, after the real final MOVE before the engine sees its result, or after the engine consumes the first verification GET chunk. The parent checks SQLite and Apache, confirms the store lock is held, sends SIGKILL and starts another engine using the same store. Retrying after a temp PUT crash uses one attempt and uploads once. Reconciliation after a final MOVE crash or lost response takes the documented Interrupted → Queued transition and charges one attempt while reusing the committed bytes. Restarting an interrupted verification keeps the attempt at zero. [State machine](../architecture/backup-state-machine.md)

For 7d, the proxy cuts the request after the specified number of bytes. The test seeds those source bytes at the recorded upload path with a raw conditional PUT and confirms them with a raw GET. It then requires a 404 at that exact path after the retry and sweep. [Transfer tests](../../tests/integration/tests/gate_b/gate_b_transfer.rs)

For 7g, a separate test binary fills the shared 64 MiB tmpfs and holds Apache's real 507 response to the engine's PUT. While the response is held, the test seeds and reads a known partial object at the in-flight item's exact path. After the engine sees 507, a raw PROPFIND must return 404 while the queue is paused and before freeing space or calling `resume()`. The test compares verified backups before the pause, during it and after resuming. [Capacity test](../../tests/integration/tests/gate_b_capacity.rs)

The concurrency test holds both final MOVE requests after their real temp PUTs, then controls the order in which Apache receives the requests. The engine that finishes first sweeps one abandoned temp in its own namespace while the peer's real temp is live. A second round reverses the order. [Concurrency tests](../../tests/integration/tests/gate_b/gate_b_concurrency.rs)
