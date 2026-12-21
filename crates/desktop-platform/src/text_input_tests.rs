//! Тесты ввода текста: что видит инструмент, какие события получает приложение, ровно один ответ.

use shell_contract::event_queue::{ShellEventReceiver, ShellQueueConfig, shell_event_channel};

use super::*;
use crate::event_link::EventLink;
use crate::run_journal::JOURNAL_FILE_NAME;
use crate::test_support::{ManualClock, TempDir, read_json_lines};

struct Rig {
    dir: TempDir,
    service: DesktopTextInput,
    tool: TextInputTool,
    receiver: ShellEventReceiver,
}

fn rig_with_queue(config: ShellQueueConfig) -> Rig {
    let dir = TempDir::new("text-input");
    let journal = RunJournal::open(dir.path(), ManualClock::starting_at(0)).expect("журнал");
    let (sender, receiver) = shell_event_channel(config).expect("очередь");
    let (service, tool) = text_input_channel(journal, EventLink::new(sender));
    Rig {
        dir,
        service,
        tool,
        receiver,
    }
}

fn rig() -> Rig {
    rig_with_queue(ShellQueueConfig::default())
}

fn request(id: u64, purpose: TextPurpose, initial_text: &str) -> TextRequest {
    TextRequest {
        id: TextRequestId(id),
        purpose,
        initial_text: initial_text.to_owned(),
        max_chars: 24,
    }
}

fn next_result(receiver: &ShellEventReceiver) -> TextInputResult {
    match receiver.try_recv() {
        Ok(ShellEvent::TextInput(result)) => result,
        other => panic!("ожидалось событие ввода текста, пришло {other:?}"),
    }
}

#[test]
fn request_reaches_the_tool_with_every_field_and_is_journaled() {
    let rig = rig();

    let outcome = rig
        .service
        .request_text(&request(7, TextPurpose::RenamePreset, "Старое имя"));

    assert_eq!(outcome, CommandOutcome::Queued);
    assert_eq!(
        rig.tool.prompts.try_recv().expect("запрос у инструмента"),
        TextPrompt {
            id: TextRequestId(7),
            purpose: TextPurpose::RenamePreset,
            initial_text: "Старое имя".to_owned(),
            max_chars: 24,
        }
    );
    let lines = read_json_lines(&rig.dir.path().join(JOURNAL_FILE_NAME));
    assert_eq!(lines[0]["service"], "text_input");
    assert_eq!(lines[0]["detail"], "id=7 назначение=rename_preset");
}

#[test]
fn entered_text_becomes_a_shell_event_with_the_same_id() {
    let rig = rig();
    rig.service.request_text(&request(1, TextPurpose::NewPresetName, ""));

    rig.tool
        .answers
        .answer(TextRequestId(1), TextAnswer::Entered("  Тёплый  ".to_owned()))
        .expect("ответ принят");

    let result = next_result(&rig.receiver);
    assert_eq!(result.id, TextRequestId(1));
    assert_eq!(
        result.outcome,
        TextInputOutcome::Entered("  Тёплый  ".to_owned()),
        "текст как есть, очистка у приёмника"
    );
}

#[test]
fn cancel_becomes_a_cancelled_outcome() {
    let rig = rig();
    rig.service.request_text(&request(2, TextPurpose::NewPresetName, ""));

    rig.tool
        .answers
        .answer(TextRequestId(2), TextAnswer::Cancelled)
        .expect("ответ принят");

    assert_eq!(next_result(&rig.receiver).outcome, TextInputOutcome::Cancelled);
}

#[test]
fn exactly_one_answer_per_request() {
    let rig = rig();
    rig.service.request_text(&request(3, TextPurpose::NewPresetName, ""));
    rig.tool
        .answers
        .answer(TextRequestId(3), TextAnswer::Cancelled)
        .expect("первый ответ");

    let second = rig
        .tool
        .answers
        .answer(TextRequestId(3), TextAnswer::Entered("поздно".to_owned()));

    assert_eq!(
        second,
        Err(TextAnswerError::NoOpenRequest {
            answered: TextRequestId(3)
        })
    );
    assert_eq!(next_result(&rig.receiver).outcome, TextInputOutcome::Cancelled);
    assert!(rig.receiver.try_recv().is_err(), "второго события нет");
}

#[test]
fn answer_without_any_request_is_refused() {
    let rig = rig();
    assert_eq!(
        rig.tool.answers.answer(TextRequestId(9), TextAnswer::Cancelled),
        Err(TextAnswerError::NoOpenRequest {
            answered: TextRequestId(9)
        })
    );
    assert!(rig.receiver.try_recv().is_err());
}

#[test]
fn newer_request_supersedes_and_a_late_answer_to_the_old_one_is_a_typed_error() {
    let rig = rig();
    rig.service.request_text(&request(10, TextPurpose::NewPresetName, ""));
    rig.service.request_text(&request(11, TextPurpose::RenamePreset, "x"));

    let late = rig
        .tool
        .answers
        .answer(TextRequestId(10), TextAnswer::Entered("старый".to_owned()));
    assert_eq!(
        late,
        Err(TextAnswerError::StaleRequest {
            answered: TextRequestId(10),
            open: TextRequestId(11)
        })
    );
    assert!(rig.receiver.try_recv().is_err(), "устаревший ответ событием не стал");

    rig.tool
        .answers
        .answer(TextRequestId(11), TextAnswer::Entered("новый".to_owned()))
        .expect("актуальный ответ");
    assert_eq!(next_result(&rig.receiver).id, TextRequestId(11));
    let prompts: Vec<_> = rig.tool.prompts.try_iter().map(|prompt| prompt.id.0).collect();
    assert_eq!(prompts, vec![10, 11], "инструмент видел оба запроса");
}

#[test]
fn tool_that_stopped_listening_gives_not_attached_and_opens_nothing() {
    let rig = rig();
    let Rig {
        service,
        tool,
        receiver,
        ..
    } = rig;
    let TextInputTool { prompts, answers } = tool;
    drop(prompts);

    assert_eq!(
        service.request_text(&request(5, TextPurpose::NewPresetName, "")),
        CommandOutcome::NotAttached
    );

    assert_eq!(
        answers.answer(TextRequestId(5), TextAnswer::Cancelled),
        Err(TextAnswerError::NoOpenRequest {
            answered: TextRequestId(5)
        }),
        "запрос, который не дошёл до инструмента, не открыт"
    );
    assert!(receiver.try_recv().is_err());
}

#[test]
fn lost_event_is_a_typed_error_and_the_answer_can_be_retried() {
    let rig = rig_with_queue(ShellQueueConfig {
        touch_capacity: 1,
        critical_capacity: 1,
    });
    // Канал вмещает 2 события: заполняем его чужими событиями.
    for _ in 0..2 {
        rig.tool.answers.events.send(ShellEvent::Resumed);
    }
    rig.service
        .request_text(&request(20, TextPurpose::VideoAudioGainDb, "0"));

    let failed = rig.tool.answers.answer(TextRequestId(20), TextAnswer::Cancelled);
    assert_eq!(
        failed,
        Err(TextAnswerError::NotDelivered {
            id: TextRequestId(20),
            delivery: SendOutcome::CriticalLost
        })
    );

    // Приёмник разобрал очередь — повтор проходит: запрос остался открытым.
    while rig.receiver.try_recv().is_ok() {}
    rig.tool
        .answers
        .answer(TextRequestId(20), TextAnswer::Cancelled)
        .expect("повторный ответ");
    assert_eq!(next_result(&rig.receiver).id, TextRequestId(20));
    let outcomes: Vec<_> = read_json_lines(&rig.dir.path().join(JOURNAL_FILE_NAME))
        .iter()
        .map(|line| {
            (
                line["call"].as_str().expect("call").to_owned(),
                line["outcome"].as_str().expect("outcome").to_owned(),
            )
        })
        .collect();
    assert_eq!(
        outcomes,
        vec![
            ("request_text".to_owned(), "accepted".to_owned()),
            ("answer".to_owned(), "failed".to_owned()),
            ("answer".to_owned(), "done".to_owned())
        ]
    );
}
