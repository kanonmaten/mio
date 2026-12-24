//! Transkription and Egna ord against a fake helper.

use std::sync::{Arc, Mutex};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Bounds, Entity, TestAppContext, WindowBounds, WindowOptions, px, size};
use mio_control::model::StatusModel;
use mio_control::desktop::Desktop;
use mio_control::operation::{Backend, Saved, Told};
use mio_control::shell::{Page, Shell};
use mio_control_core::ai_settings::key_fingerprint;
use mio_control_core::command::{Command, Unit, UnitAction};
use mio_control_core::helper_client::HelperError;
use mio_control_core::settings::SettingsFile;
use serde_json::{Value, json};

type Calls = Arc<Mutex<Vec<(Command, Option<Vec<u8>>)>>>;

fn open(cx: &mut TestAppContext, page: Page) -> (gpui_kit::AnyWindowHandle, Entity<Shell>, Calls) {
    open_refusing(cx, page, None)
}

/// The page with a helper that refuses `refused`, as when the password dialog is cancelled.
fn open_refusing(cx: &mut TestAppContext, page: Page, refused: Option<Command>) -> (gpui_kit::AnyWindowHandle, Entity<Shell>, Calls) {
    cx.update(gpui_kit::init);
    cx.update(mio_control::theme::init);
    let calls: Calls = Arc::default();
    let recorded = calls.clone();
    // The settings file: a save changes what the next reading answers.
    let values = Mutex::new(json!({ "MIO_MODEL_ID": "KlangAI/pianissimo-sv", "MIO_MODEL_REVISION": "0123456789abcdef0123456789abcdef01234567",
        "MIO_DIARIZATION_REVISION": "89abcdef0123456789abcdef0123456789abcdef" }));
    cx.update(|cx| {
        cx.set_global(Backend {
            helper: Arc::new(move |command: &Command, stdin: Option<&[u8]>| {
                recorded.lock().unwrap().push((command.clone(), stdin.map(<[u8]>::to_vec)));
                if refused.as_ref() == Some(command) {
                    return Err(HelperError::Failed("Nekat i testet.".into()));
                }
                let mut values = values.lock().unwrap();
                if *command == Command::WriteSettings(SettingsFile::Transcription) {
                    let request: Value = serde_json::from_slice(stdin.unwrap()).unwrap();
                    let values = values.as_object_mut().unwrap();
                    values.extend(request["set"].as_object().unwrap().clone());
                    values.retain(|key, _| !request["remove"].as_array().unwrap().iter().any(|removed| removed == key));
                }
                Ok(match command {
                    Command::ReadSettings(SettingsFile::Transcription) => json!({ "exists": true, "values": *values,
                        "secrets": { "MIO_TRANSCRIPTION_TOKEN": key_fingerprint("fixture_transcription_token") } }).to_string().into_bytes(),
                    Command::ReadVocabulary => "# Egna ord\nÅsa Lindqvist\n".as_bytes().to_vec(),
                    _ => b"{}".to_vec(),
                })
            }),
            catalog: Arc::new(|| Err("ingen gateway i testet".into())),
            openrouter_models: Arc::new(|| Err("inte i testet".into())),
        })
    });
    let status = cx.update(|cx| cx.new(|_| StatusModel::default()));
    let (handle, shell) = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions { window_bounds: Some(WindowBounds::Windowed(Bounds::new(Default::default(), size(px(900.), px(1400.))))), ..Default::default() },
            cx,
            |window, cx| cx.new(|cx| Shell::new(status, window, cx)),
        )
        .expect("open test window")
    });
    cx.update(|cx| shell.update(cx, |shell, cx| shell.show(page, cx)));
    (handle, shell, calls)
}

fn step(cx: &mut TestAppContext, handle: gpui_kit::AnyWindowHandle, act: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App)) {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        act(window, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_new_word_is_counted_and_saved_then_pianissimo_restarts(cx: &mut TestAppContext) {
    let (handle, _, calls) = open(cx, Page::Words);
    step(cx, handle, |window, cx| window.click("edit-words", cx));
    step(cx, handle, |window, cx| {
        assert_eq!(window.find("words-count").label(), Some("1 av högst 500 ord används"));
        window.click("words-editor", cx);
        window.press("ctrl-end", cx);
        window.input("Installationsteknik\n", cx);
    });
    step(cx, handle, |window, cx| {
        assert_eq!(window.find("words-count").label(), Some("2 av högst 500 ord används"));
        window.click("save-words", cx);
    });
    let calls = calls.lock().unwrap();
    let (_, written) = calls.iter().find(|(command, _)| *command == Command::WriteVocabulary).expect("the list was written");
    assert_eq!(String::from_utf8(written.clone().unwrap()).unwrap(), "# Egna ord\nÅsa Lindqvist\nInstallationsteknik\n");
    assert!(calls.iter().any(|(command, _)| *command == Command::Unit(UnitAction::Restart, Unit::Transcription)));
}

/// A cancelled password or a failed write must not cost what was typed (MIO-124).
#[gpui_kit::test]
fn a_save_that_fails_keeps_what_was_typed(cx: &mut TestAppContext) {
    let (handle, _, calls) = open_refusing(cx, Page::Words, Some(Command::WriteVocabulary));
    step(cx, handle, |window, cx| window.click("edit-words", cx));
    step(cx, handle, |window, cx| {
        window.click("words-editor", cx);
        window.press("ctrl-end", cx);
        window.input("Installationsteknik\n", cx);
    });
    step(cx, handle, |window, cx| window.click("save-words", cx));
    step(cx, handle, |window, _| assert_eq!(window.find("words-count").label(), Some("2 av högst 500 ord används")));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.iter().filter(|(command, _)| *command == Command::ReadVocabulary).count(), 1, "the file is not read over the text");
    assert!(!calls.iter().any(|(command, _)| matches!(command, Command::Unit(..))), "nothing to restart for");
}

#[gpui_kit::test]
fn changes_made_while_a_save_runs_are_kept(cx: &mut TestAppContext) {
    let (handle, shell, calls) = open(cx, Page::Words);
    step(cx, handle, |window, cx| window.click("edit-words", cx));
    step(cx, handle, |window, cx| {
        window.click("words-editor", cx);
        window.press("ctrl-end", cx);
        window.input("Installationsteknik\n", cx);
    });
    // One step: the save has not run until the step is over.
    step(cx, handle, |window, cx| {
        window.click("save-words", cx);
        window.click("words-editor", cx);
        window.press("ctrl-end", cx);
        window.input("Relä\n", cx);
    });
    step(cx, handle, |window, _| {
        assert_eq!(window.find("words-count").label(), Some("3 av högst 500 ord används"));
        assert_ne!(window.find("save-words").disabled(), Some(true), "the last word is not saved yet");
    });

    cx.update(|cx| shell.update(cx, |shell, cx| shell.show(Page::Transcription, cx)));
    cx.run_until_parked();
    step(cx, handle, |window, cx| window.click("edit-transcription", cx));
    step(cx, handle, |window, cx| window.click("unpin-speakers", cx));
    calls.lock().unwrap().clear();
    step(cx, handle, |window, cx| {
        window.click("save-transcription", cx);
        window.click("preprocess", cx);
    });
    let settings: Vec<(Command, Option<Value>)> = calls.lock().unwrap().iter()
        .filter(|(command, _)| !matches!(command, Command::Unit(..)))
        .map(|(command, stdin)| (command.clone(), stdin.as_deref().map(|bytes| serde_json::from_slice(bytes).unwrap())))
        .collect();
    assert_eq!(settings, [
        (Command::WriteSettings(SettingsFile::Transcription), Some(json!({ "set": {}, "remove": ["MIO_DIARIZATION_REVISION"] }))),
        (Command::ReadSettings(SettingsFile::Transcription), None),
    ]);
    // Only the choice made during the save is left, and the saved one shows as done.
    step(cx, handle, |window, _| {
        assert_eq!(window.find("changes").label(), Some("1 ändringar"));
        assert!(window.try_find("unpin-speakers").is_none(), "the model is no longer pinned");
    });
}

#[gpui_kit::test]
fn a_window_closed_during_a_save_still_restarts_and_tells(cx: &mut TestAppContext) {
    let (handle, _, calls) = open_refusing(cx, Page::Words, Some(Command::Unit(UnitAction::Restart, Unit::Transcription)));
    let told: Arc<Mutex<Vec<String>>> = Arc::default();
    let heard = told.clone();
    cx.update(|cx| cx.set_global(Desktop(Arc::new(move |alert| heard.lock().unwrap().push(alert.body.clone())))));
    step(cx, handle, |window, cx| window.click("edit-words", cx));
    step(cx, handle, |window, cx| {
        window.click("words-editor", cx);
        window.input("Åska\n", cx);
    });
    step(cx, handle, |window, cx| {
        window.click("save-words", cx);
        window.remove_window();
    });
    assert!(calls.lock().unwrap().iter().any(|(command, _)| *command == Command::Unit(UnitAction::Restart, Unit::Transcription)));
    assert_eq!(*told.lock().unwrap(), ["Ordlistan är sparad, men Pianissimo gick inte att starta om. Nekat i testet."]);
}

#[test]
fn a_failed_restart_says_that_the_change_was_saved() {
    let failed = || HelperError::Failed("Fel.".into());
    let told = |saved: Saved| match saved.told(Unit::Gateway, "Klart.", "Sparat") {
        Told::Done(text) | Told::Partly(text) | Told::Failed(text) => text,
    };
    assert_eq!(told(Saved::Done), "Klart.");
    assert_eq!(told(Saved::NotRestarted(failed())), "Sparat, men AI-gatewayen gick inte att starta om. Fel.");
    assert_eq!(told(Saved::NotWritten(failed())), "Fel.");
}

#[gpui_kit::test]
fn turning_off_speaker_labels_is_shown_and_saved(cx: &mut TestAppContext) {
    let (handle, _, calls) = open(cx, Page::Transcription);
    step(cx, handle, |window, cx| window.click("edit-transcription", cx));
    step(cx, handle, |window, cx| {
        assert_eq!(window.find("changes").label(), Some("Inga ändringar."));
        window.click("speaker-labels", cx);
    });
    step(cx, handle, |window, cx| {
        assert_eq!(window.find("changes").label(), Some("1 ändringar"));
        window.click("save-transcription", cx);
    });
    let calls = calls.lock().unwrap();
    let (_, stdin) = calls.iter().find(|(command, _)| *command == Command::WriteSettings(SettingsFile::Transcription)).expect("settings were written");
    let request: Value = serde_json::from_slice(stdin.as_ref().unwrap()).unwrap();
    assert_eq!(request, json!({ "set": { "MIO_SPEAKER_LABELS": "0" }, "remove": [] }));
    assert!(calls.iter().any(|(command, _)| *command == Command::Unit(UnitAction::Restart, Unit::Transcription)));
}
