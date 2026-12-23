//! Позиция воспроизведения: каждый тест проверяет, какой кадр и с каким номером выйдет.

use std::sync::Arc;

use camera_contract::fixtures::camera_id;
use camera_source::{EndOfMaterial, WarmUpState};

use super::super::playlist::{Playlist, Shot};
use super::{Director, Opening, Take};
use crate::phone_tempo::PhoneQueue;

/// Список: камера "2" — кадры 0..3 (отрезок 0), камера "3" — кадры 3..5 (отрезок 1), снова "2" — 5..7 (отрезок 2).
fn playlist() -> Arc<Playlist> {
    let runs = [("2", 3), ("3", 2), ("2", 2)];
    let mut shots = Vec::new();
    let mut run_cameras = Vec::new();
    for (run, (camera, count)) in runs.into_iter().enumerate() {
        run_cameras.push(camera_id(camera));
        for item in 0..count {
            let order = i64::try_from(shots.len()).expect("мало кадров");
            shots.push(Shot {
                run,
                item,
                scene_ns: 1_000 + order * 10,
                recorded_frame_number: Some(100 + order),
                gaps_before: Vec::new(),
                phone_queue: PhoneQueue::Kept,
            });
        }
    }
    Arc::new(Playlist {
        shots,
        run_cameras,
        first_useful_ns: Some(1_020),
    })
}

/// Подаёт `count` кадров и возвращает (кадр, отрезок, поколение, номер).
fn play(director: &mut Director, count: usize) -> Vec<(usize, usize, u64, Option<i64>)> {
    (0..count)
        .filter_map(|_| {
            let position = director.peek()?;
            let number = director.number_for(position.index);
            director.emitted(position);
            Some((position.index, position.run, position.generation, number))
        })
        .collect()
}

#[test]
fn every_shot_comes_once_in_order_with_its_run() {
    let mut director = Director::new(playlist(), EndOfMaterial::HoldLastFrame);
    let played = play(&mut director, 10);
    assert_eq!(
        played.iter().map(|(index, run, ..)| (*index, *run)).collect::<Vec<_>>(),
        vec![
            (0, 0),
            (1, 0),
            (2, 0),
            (3, 1),
            (4, 1),
            (5, 2),
            (6, 2),
            (6, 2),
            (6, 2),
            (6, 2)
        ]
    );
    assert!(director.is_holding(), "в конце без повтора позиция стоит");
    assert_eq!(director.repeats(), 3);
    let numbers: Vec<i64> = played.iter().filter_map(|(.., number)| *number).collect();
    assert_eq!(numbers, (100..110).collect::<Vec<_>>(), "номера повторов растут подряд");
}

#[test]
fn laps_change_generation_and_numbers_keep_growing() {
    let mut director = Director::new(playlist(), EndOfMaterial::Repeat);
    let played = play(&mut director, 21);
    assert_eq!(director.lap(), 3);
    assert_eq!(played[6].2, 0);
    assert_eq!((played[7].0, played[7].2), (0, 1), "виток начинается с первого кадра");
    assert_eq!((played[14].0, played[14].2), (0, 2));
    let numbers: Vec<i64> = played.iter().filter_map(|(.., number)| *number).collect();
    assert_eq!(numbers.len(), 21);
    assert!(numbers.windows(2).all(|pair| pair[1] > pair[0]), "{numbers:?}");
    // Виток не рвёт шаг номеров: после 106 идёт 107.
    assert_eq!(numbers[7], numbers[6] + 1);
}

#[test]
fn restart_starts_a_new_stream_and_repeat_revives_a_held_material() {
    let mut director = Director::new(playlist(), EndOfMaterial::HoldLastFrame);
    director.restart();
    assert_eq!(director.lap(), 1, "неигравший материал уже в начале");
    play(&mut director, 7);
    assert_eq!(director.peek().map(|position| position.take), Some(Take::Repeat));
    director.restart();
    let position = director.peek().expect("после «сначала» идёт");
    assert_eq!((position.index, position.generation), (0, 1));

    play(&mut director, 7);
    assert_eq!(director.peek().map(|position| position.index), Some(6));
    director.set_at_end(EndOfMaterial::Repeat);
    assert_eq!(director.peek().map(|position| position.index), Some(0));
    assert!(!director.is_holding());
}

#[test]
fn a_frame_emitted_after_restart_does_not_move_the_new_lap() {
    let mut director = Director::new(playlist(), EndOfMaterial::Repeat);
    play(&mut director, 4);
    let in_flight = director.peek().expect("кадр в пути");
    director.restart();
    director.emitted(in_flight);
    assert_eq!(director.peek().map(|position| position.index), Some(0));
}

#[test]
fn opening_a_camera_goes_to_its_next_run_and_wraps_to_the_first() {
    let mut director = Director::new(playlist(), EndOfMaterial::HoldLastFrame);
    assert_eq!(
        director.open_camera(&camera_id("3")),
        Opening::At(3),
        "первый поток камеры 3"
    );
    assert_eq!(
        director.open_camera(&camera_id("3")),
        Opening::At(3),
        "перенастройка — с того же места"
    );
    play(&mut director, 1);
    assert_eq!(
        director.open_camera(&camera_id("2")),
        Opening::At(5),
        "следующий отрезок камеры 2"
    );
    play(&mut director, 1);
    assert_eq!(
        director.open_camera(&camera_id("3")),
        Opening::At(3),
        "дальше камеры 3 нет — первый её отрезок"
    );
    assert_eq!(director.open_camera(&camera_id("9")), Opening::NoSuchCamera);
}

#[test]
fn opening_after_the_end_starts_over() {
    let mut director = Director::new(playlist(), EndOfMaterial::HoldLastFrame);
    play(&mut director, 7);
    assert_eq!(director.open_camera(&camera_id("2")), Opening::At(0));
    assert!(!director.is_holding());
}

#[test]
fn numbers_grow_even_when_the_position_goes_back() {
    let mut director = Director::new(playlist(), EndOfMaterial::HoldLastFrame);
    play(&mut director, 5);
    // Камера 2 дальше: отрезок 2; возвращаемся к отрезку камеры 3 (номера записи меньше уже отданных).
    director.open_camera(&camera_id("2"));
    play(&mut director, 1);
    director.open_camera(&camera_id("3"));
    let numbers: Vec<i64> = play(&mut director, 2).into_iter().filter_map(|row| row.3).collect();
    assert_eq!(numbers, vec![106, 107]);
}

#[test]
fn read_ahead_wraps_only_when_the_material_repeats() {
    let mut director = Director::new(playlist(), EndOfMaterial::Repeat);
    play(&mut director, 6);
    assert_eq!(director.upcoming(3), vec![6, 0, 1]);
    director.set_at_end(EndOfMaterial::HoldLastFrame);
    // За последним кадром позиция встанет и будет подавать его же.
    assert_eq!(director.upcoming(3), vec![6, 6, 6]);
}

#[test]
fn a_pause_repeats_the_last_frame_and_a_step_moves_it_by_exactly_that_many() {
    let mut director = Director::new(playlist(), EndOfMaterial::Repeat);
    director.set_paused(true);
    // До первого кадра пауза встаёт на первом.
    let shown = play(&mut director, 4);
    assert_eq!(shown.iter().map(|row| row.0).collect::<Vec<_>>(), vec![0, 0, 0, 0]);
    assert_eq!(director.upcoming(3), vec![0, 0, 0]);

    director.add_steps(2);
    assert_eq!(director.upcoming(4), vec![1, 2, 2, 2]);
    let stepped = play(&mut director, 4);
    assert_eq!(stepped.iter().map(|row| row.0).collect::<Vec<_>>(), vec![1, 2, 2, 2]);
    assert_eq!(director.repeats(), 2);

    director.set_paused(false);
    let resumed = play(&mut director, 3);
    assert_eq!(
        resumed.iter().map(|row| row.0).collect::<Vec<_>>(),
        vec![3, 4, 5],
        "ни пропуска, ни повтора"
    );
}

#[test]
fn an_exact_step_moves_a_standing_position_by_one_frame_and_leaves_the_pause_on() {
    let mut director = Director::new(playlist(), EndOfMaterial::Repeat);
    director.set_paused(true);
    director.set_follows_still(true);
    play(&mut director, 2);

    director.set_exact_step(true);
    assert_eq!(director.upcoming(3), vec![1, 1, 1], "читается следующий кадр");
    let stepped = play(&mut director, 3);
    assert_eq!(stepped.iter().map(|row| row.0).collect::<Vec<_>>(), vec![1, 1, 1]);
    assert!(director.is_paused());
    assert_eq!(director.repeats(), 2, "один новый кадр и два повтора его же");
}

#[test]
fn a_still_frame_survives_a_reconfiguration_and_a_camera_change_shows_the_other_camera() {
    let mut director = Director::new(playlist(), EndOfMaterial::HoldLastFrame);
    director.set_paused(true);
    director.open_camera(&camera_id("2"));
    play(&mut director, 1);

    assert_eq!(director.open_camera(&camera_id("2")), Opening::At(0));
    assert_eq!(director.peek().map(|position| position.take), Some(Take::Repeat));

    assert_eq!(director.open_camera(&camera_id("3")), Opening::At(3));
    let other = director.peek().expect("кадр камеры 3");
    assert_eq!((other.index, other.take), (3, Take::Advance));
}

#[test]
fn warm_up_depends_on_the_stream_start_and_the_boundary() {
    let director = Director::new(playlist(), EndOfMaterial::Repeat);
    assert_eq!(director.warm_up(0, 0), WarmUpState::WarmingUp);
    assert_eq!(director.warm_up(0, 2), WarmUpState::Passed);
    assert_eq!(director.warm_up(3, 5), WarmUpState::StartedMidway);
    let unknown = Director::new(
        Arc::new(Playlist {
            first_useful_ns: None,
            ..playlist().as_ref().clone()
        }),
        EndOfMaterial::Repeat,
    );
    assert_eq!(unknown.warm_up(0, 6), WarmUpState::Unknown);
}
