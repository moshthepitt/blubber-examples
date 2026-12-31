//! Host-only contract, account roundtrip, and proptest state checks for `01-todo-notes`.

#![forbid(unsafe_code)]

use blubber::{Address, FixedOption};
use blubber_example_todo_notes::{logic, Board, BoardInit, TaskInit, TaskStatus};
use proptest::prelude::*;

#[test]
fn generated_ts_matches_rustc_contract() {
    let ts = include_str!("../ts/schema.ts");
    let json = blubber::export_schema_json(&[Board::EXPORT]).expect("export schema IR");
    let doc = blubber_codegen::load_schema_json(&json).expect("load schema IR");
    let expected = blubber_codegen::emit_typescript(
        &doc,
        &blubber_codegen::TsEmitOptions {
            emit_kit_helpers: true,
            program_id: None,
        },
    );
    assert_eq!(ts, expected, "Board TS contract drifted from rustc");
}

#[test]
fn host_slice_store_lifecycle_and_prune() {
    let owner = Address::new_from_array([7; 32]);
    let mut backing = vec![0u8; 4096];

    Board::init(
        &mut backing,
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

    let kept = Board::edit(&mut backing, |mut board| {
        board.tasks().push(TaskInit {
            id: 0,
            due_at: FixedOption::some(1_700_000_000),
            status: TaskStatus::Open,
            body: "Ship Blubber examples",
            tag: Some("p0"),
        })?;
        board.tasks().push(TaskInit {
            id: 1,
            due_at: FixedOption::none(),
            status: TaskStatus::Done {
                completed_at: 1_700_000_123,
            },
            body: "Old done item",
            tag: None,
        })?;
        board.set_next_id(2);

        let len = board.tasks().len()?;
        let mut idx = len;
        while idx > 0 {
            idx -= 1;
            let keep = {
                let tasks = board.tasks();
                let tasks = tasks.as_ref()?;
                let Some(task) = tasks.get(idx)? else {
                    continue;
                };
                logic::keep_on_prune(task.status()?)
            };
            if !keep {
                board.tasks().remove(idx)?;
            }
        }
        board.tasks().len()
    })
    .unwrap();
    assert_eq!(kept, 1);

    Board::verify(&backing).unwrap();
    let view = Board::open(&backing).unwrap();
    assert_eq!(view.title().unwrap(), "Sprint 1");
    assert_eq!(view.tasks().unwrap().len().unwrap(), 1);
    let first_task = view.tasks().unwrap().get(0).unwrap().unwrap();
    assert_eq!(first_task.body().unwrap(), "Ship Blubber examples");
    assert_eq!(first_task.tag().unwrap(), Some("p0"));
    assert_eq!(
        first_task.due_at().unwrap().into_inner(),
        Some(1_700_000_000)
    );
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
        let before = Board::init(
            &mut backing,
            BoardInit {
                owner,
                bump: 255,
                archived: false,
                next_id: 0,
                title: "prop",
                tasks: &[],
            },
        )
        .unwrap() as usize;

        let after = Board::edit(&mut backing, |mut board| {
            board.tasks().push(TaskInit {
                id: 0,
                due_at: FixedOption::none(),
                status: TaskStatus::Open,
                body: &body,
                tag: tag.as_deref(),
            })?;
            Ok(board.used_len() as usize)
        })
        .unwrap();
        let growth = after - before;
        let headroom = logic::add_task_headroom(body.len(), tag.as_deref().map(str::len));
        prop_assert!(
            headroom >= growth,
            "headroom {headroom} < actual growth {growth}"
        );
    }
}
