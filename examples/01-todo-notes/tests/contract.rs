//! Host-only contract, SliceStore roundtrip, and proptest state checks for `01-todo-notes`.

#![forbid(unsafe_code)]

use blubber::{Address, FixedOption, SliceStore};
use blubber_example_todo_notes::{logic, Board, BoardInit, TaskInit, TaskStatus};
use proptest::prelude::*;

#[test]
fn generated_ts_matches_rustc_contract() {
    let ts = include_str!("../ts/schema.ts");
    blubber_codegen::assert_ts_contract::<Board>(ts).expect("Board TS contract drifted from rustc");
}

#[test]
fn host_slice_store_lifecycle_and_prune() {
    let owner = Address::new_from_array([7; 32]);
    let mut backing = vec![0u8; 4096];
    let mut store = SliceStore::new(&mut backing);

    let mut board = Board::initialize(
        &mut store,
        BoardInit {
            owner,
            bump: 254,
            archived: false,
            next_id: 0,
            title: "Sprint 1",
            tasks: &[],
        },
    )
    .unwrap();

    board
        .tasks_mut()
        .push(TaskInit {
            id: 0,
            due_at: FixedOption::some(1_700_000_000),
            status: TaskStatus::Open,
            body: "Ship Blubber examples",
            tag: Some("p0"),
        })
        .unwrap();
    board
        .tasks_mut()
        .push(TaskInit {
            id: 1,
            due_at: FixedOption::none(),
            status: TaskStatus::Done {
                completed_at: 1_700_000_123,
            },
            body: "Old done item",
            tag: None,
        })
        .unwrap();
    board.next_id_mut().set(2).unwrap();

    let kept = board
        .tasks_mut()
        .try_retain(|t| Ok(logic::keep_on_prune(t.try_status()?)))
        .unwrap();
    assert_eq!(kept, 1);
    board.commit().unwrap();

    let view = Board::load(&backing).unwrap();
    assert_eq!(view.try_title().unwrap(), "Sprint 1");
    assert_eq!(view.tasks().try_len().unwrap(), 1);
    let t0 = view.tasks().try_get(0).unwrap().unwrap();
    assert_eq!(t0.try_body().unwrap(), "Ship Blubber examples");
    assert_eq!(t0.try_tag().unwrap(), Some("p0"));
    assert_eq!(t0.try_due_at().unwrap().into_inner(), Some(1_700_000_000));
}

proptest! {
    #[test]
    fn next_task_id_is_monotonic_and_overflow_safe(id in any::<u32>()) {
        match logic::next_task_id(id) {
            Ok(next) => prop_assert_eq!(next, id + 1),
            Err(_) => prop_assert_eq!(id, u32::MAX),
        }
    }

    #[test]
    fn add_task_headroom_covers_real_encoded_growth(
        body in "[a-z0-9 ]{0,200}",
        tag in proptest::option::of("[a-z0-9]{0,32}")
    ) {
        let owner = Address::new_from_array([9; 32]);
        let mut backing = vec![0u8; 4096];
        let mut store = SliceStore::new(&mut backing);
        let board = Board::initialize(
            &mut store,
            BoardInit {
                owner,
                bump: 255,
                archived: false,
                next_id: 0,
                title: "prop",
                tasks: &[],
            },
        )
        .unwrap();
        let before = board.commit().unwrap().used_len as usize;

        let mut store = SliceStore::new(&mut backing);
        let mut board = Board::load_mut(&mut store).unwrap();
        board
            .tasks_mut()
            .push(TaskInit {
                id: 0,
                due_at: FixedOption::none(),
                status: TaskStatus::Open,
                body: &body,
                tag: tag.as_deref(),
            })
            .unwrap();
        let after = board.commit().unwrap().used_len as usize;
        let growth = after - before;
        let headroom = logic::add_task_headroom(body.len(), tag.as_deref().map(str::len));
        prop_assert!(
            headroom >= growth,
            "headroom {headroom} < actual growth {growth}"
        );
    }
}
