use std::sync::Arc;

use opennas_core::state::BackupState;
use opennas_integration_tests::{Fixture, Snapshot, hash, run};
use uuid::Uuid;

use crate::fault_proxy::{Action, FaultProxy, Pause, Rule};

fn before_move(fixture: &Fixture, occurrence: usize, pause: &Arc<Pause>) -> Rule {
    Rule::new(
        "MOVE",
        format!("/dav/test/{}/*.part", fixture.temp_folder()),
        occurrence,
        Action::PauseBeforeUpstream(Arc::clone(pause)),
    )
}

#[tokio::test]
async fn concurrent_stores_use_suffixes_and_neither_sweep_touches_the_other_live_temp() {
    let a = Fixture::new("parallel");
    let b = Fixture::with_label(a.label.clone());
    assert_ne!(a.temp_folder(), b.temp_folder());
    assert_eq!(a.folder(), b.folder());
    let first = [Arc::new(Pause::default()), Arc::new(Pause::default())];
    let second = [Arc::new(Pause::default()), Arc::new(Pause::default())];
    // Keep the same proxy URL across store reopens. In the first round A
    // issues one MOVE and B issues two including the conflict retry.
    let proxy = FaultProxy::start(
        &a.env,
        vec![
            before_move(&a, 1, &first[0]),
            before_move(&b, 1, &first[1]),
            before_move(&b, 3, &second[0]),
            before_move(&a, 2, &second[1]),
        ],
    )
    .await;
    let mut expected = Snapshot::new();
    // Both pairs get as far as MOVE before either MOVE is allowed through.
    // Alternate which request proceeds first so both sweep against a live temp.
    assert_conflict_round(
        &a,
        &b,
        "first.jpg",
        "first (2).jpg",
        &mut expected,
        &proxy,
        &first,
    )
    .await;
    assert_conflict_round(
        &b,
        &a,
        "second.jpg",
        "second (2).jpg",
        &mut expected,
        &proxy,
        &second,
    )
    .await;
    assert_eq!(expected.len(), 4);
}

async fn assert_conflict_round(
    winner: &Fixture,
    follower: &Fixture,
    name: &str,
    suffixed: &str,
    expected: &mut Snapshot,
    proxy: &FaultProxy,
    [winner_pause, follower_pause]: &[Arc<Pause>; 2],
) {
    let raw = winner.env.raw();
    let hit_offset = proxy.hits().len();
    let first_engine = winner.engine_to(proxy.url(), false);
    let second_engine = follower.engine_to(proxy.url(), false);
    first_engine.start().await.unwrap();
    second_engine.start().await.unwrap();
    let winner_bytes = format!("first original for {name}");
    let follower_bytes = format!("different original for {name}");
    winner.seed(name, winner_bytes.as_bytes());
    follower.seed(name, follower_bytes.as_bytes());
    let first_id = winner.enqueue(&first_engine, name).await;
    let second_id = follower.enqueue(&second_engine, name).await;
    let original = format!("{}/Files/{name}", winner.folder());
    assert_eq!(
        winner.item(first_id).remote_path.unwrap().to_string(),
        original
    );
    assert_eq!(
        follower.item(second_id).remote_path.unwrap().to_string(),
        original
    );

    let ((), second) = tokio::join!(
        async {
            let (first, ()) = tokio::join!(run(&first_engine), async {
                tokio::join!(winner_pause.reached(), follower_pause.reached());
                assert_eq!(raw.snapshot(&winner.folder()).await, *expected);
                let first = winner.item(first_id);
                assert_eq!(first.state, BackupState::Transferring);
                assert_eq!(
                    raw.snapshot(&winner.temp_folder()).await,
                    Snapshot::from([(
                        first.temp_path.unwrap().to_string(),
                        hash(winner_bytes.as_bytes())
                    )])
                );
                winner_pause.release();
            });
            assert_eq!((first.uploaded, first.verified), (1, 1));
            let second = follower.item(second_id);
            assert_eq!(second.state, BackupState::Transferring);
            let temp_path = second.temp_path.unwrap().to_string();
            let live = Snapshot::from([(temp_path.clone(), hash(follower_bytes.as_bytes()))]);
            assert_eq!(raw.snapshot(&follower.temp_folder()).await, live);
            let orphan = format!("{}/{}.part", winner.temp_folder(), Uuid::new_v4());
            let abandoned = b"abandoned fixture temp";
            raw.seed(&orphan, abandoned).await;
            assert_eq!(
                raw.snapshot(&winner.temp_folder()).await,
                Snapshot::from([(orphan, hash(abandoned))]),
            );
            assert_eq!(first_engine.sweep_temp().await.unwrap(), 1);
            winner.assert_no_temps().await;
            assert_eq!(raw.snapshot(&follower.temp_folder()).await, live);
            assert_eq!(raw.get(&temp_path).await, follower_bytes.as_bytes());
            let (path, first_hash) = winner
                .assert_verified(first_id, &winner.source.join(name), &raw)
                .await;
            assert_eq!(path, original);
            assert_eq!(expected.insert(path, first_hash), None);
            assert_eq!(raw.snapshot(&winner.folder()).await, *expected);
            follower_pause.release();
        },
        run(&second_engine)
    );
    assert_eq!((second.uploaded, second.verified), (1, 1));
    assert_eq!(
        (
            winner.item(first_id).attempt,
            follower.item(second_id).attempt
        ),
        (0, 0)
    );
    let hits = &proxy.hits()[hit_offset..];
    assert_eq!(hits.len(), 2);
    assert!(
        hits[0]
            .upstream_status
            .is_some_and(|status| (200..300).contains(&status))
    );
    assert_eq!(hits[1].upstream_status, Some(412));
    assert_eq!(hits[0].destination, hits[1].destination);

    let (path, second_hash) = follower
        .assert_verified(second_id, &follower.source.join(name), &raw)
        .await;
    assert_eq!(path, format!("{}/Files/{suffixed}", follower.folder()));
    assert_eq!(expected.insert(path, second_hash), None);
    assert_eq!(raw.snapshot(&winner.folder()).await, *expected);
    winner.assert_no_temps().await;
    follower.assert_no_temps().await;
}

#[tokio::test]
async fn foreign_destination_created_after_put_survives_move_and_forces_suffix() {
    let fixture = Fixture::new("foreign-move");
    let gate = Arc::new(Pause::default());
    let proxy = FaultProxy::start(&fixture.env, vec![before_move(&fixture, 1, &gate)]).await;
    let engine = fixture.engine_to(proxy.url(), false);
    engine.start().await.unwrap();
    let name = "photo.jpg";
    let foreign = b"foreign client created this after the temp PUT";
    let original = b"OpenNAS must back up these bytes under a suffix";
    fixture.seed(name, original);
    let id = fixture.enqueue(&engine, name).await;
    let path = format!("{}/Files/{name}", fixture.folder());
    let raw = fixture.env.raw();

    let (summary, ()) = tokio::join!(run(&engine), async {
        gate.reached().await;
        let item = fixture.item(id);
        assert_eq!(item.state, BackupState::Transferring);
        assert!(item.final_write_pending);
        let temp = item.temp_path.unwrap().to_string();
        assert_eq!(raw.get(&temp).await, original.as_slice());
        assert_eq!(
            raw.snapshot(&fixture.temp_folder()).await,
            Snapshot::from([(temp, hash(original))])
        );
        assert!(raw.snapshot(&fixture.folder()).await.is_empty());
        raw.seed(&path, foreign).await;
        assert_eq!(
            raw.snapshot(&fixture.folder()).await,
            Snapshot::from([(path.clone(), hash(foreign))])
        );
        gate.release();
    });
    assert_eq!((summary.uploaded, summary.verified), (1, 1));
    assert_eq!(proxy.hits().len(), 1);
    assert_eq!(proxy.hits()[0].upstream_status, Some(412));
    let item = fixture.item(id);
    assert_eq!((item.attempt, item.conflict_index), (0, 1));
    let (placed, placed_hash) = fixture
        .assert_verified(id, &fixture.source.join(name), &raw)
        .await;
    assert_eq!(placed, format!("{}/Files/photo (2).jpg", fixture.folder()));
    assert_eq!(raw.get(&path).await, foreign.as_slice());
    assert_eq!(
        raw.snapshot(&fixture.folder()).await,
        Snapshot::from([(path, hash(foreign)), (placed, placed_hash)])
    );
    engine.sweep_temp().await.unwrap();
    fixture.assert_no_temps().await;
}
