//! Exercise selection, input routing and refresh scheduling with local job snapshots.

use super::*;
#[test]
fn keep_selection_on_refresh() {
    let mut app = App::default();
    app.replace(slurm::jobs("1|RUNNING|0|n|same\n2|RUNNING|0|n|same", ""));
    app.move_by(1);
    app.stderr = true;
    app.log = Refresh::default();
    app.preview = "last snapshot".into();
    app.replace(slurm::jobs("2|RUNNING|0|n|same\n1|RUNNING|0|n|same", ""));
    assert_eq!(app.selected().unwrap().id, "2");
    assert!(app.stderr);
    assert_eq!(app.preview, "last snapshot");
    assert!(app.log.wait().is_none());
    app.replace(vec![]);
    assert!(app.selected().is_none());
}

#[test]
fn new_selection_clears_the_previous_log() {
    let mut app = App::default();
    app.replace(slurm::jobs(
        "1|RUNNING|0|n|same\n2|PENDING|0|Priority|same",
        "",
    ));
    assert!(app.log.wait().is_some());
    app.preview = "old output".into();
    app.stderr = true;
    app.move_by(1);
    assert!(!app.stderr);
    assert!(app.log.wait().is_none());
    assert!(app.preview.is_empty());
    app.refresh();
    assert!(app.log.wait().is_none());
    app.replace(slurm::jobs("2|RUNNING|0|n|same", ""));
    assert!(app.log.wait().is_some());
}

#[test]
fn scroll_freezes_the_snapshot_until_end() {
    let mut reader = Reader {
        page: 5,
        bottom: 9,
        ..Default::default()
    };
    reader.scroll(KeyCode::PageUp, "original", 1);
    reader.scroll(KeyCode::Up, "new", 1);
    assert_eq!(reader.paused, Some((3, "original".into())));
    reader.scroll(KeyCode::Home, "new", 1);
    assert_eq!(reader.paused.as_ref().unwrap().0, 0);
    reader.scroll(KeyCode::Char('G'), "new", 1);
    assert!(reader.paused.is_none());
}

#[test]
fn live_then_accounting_then_failed_history() {
    let mut app = App {
        live: slurm::jobs("4|RUNNING|1|n|test", ""),
        ..App::default()
    };
    app.merge();
    app.live.clear();
    app.merge();
    assert_eq!(app.selected().unwrap().state, "ACCOUNTING");
    app.recent = slurm::history(
        "4|FAILED|1|n|2026-12-12T01:00:00|1:0|p|submit|start|limit||/dir|test",
        "",
    );
    app.merge();
    assert!(app.stderr);
    assert_eq!(app.selected().unwrap().exit, "1:0");
    app.live = slurm::jobs("4|RUNNING|1|n|test", "");
    app.merge();
    assert_eq!(app.visible.len(), 1);
    assert_eq!(app.selected().unwrap().state, "RUNNING");
}

#[test]
fn filtering_is_local_and_cancel_restores_selection() {
    let mut app = App {
        live: slurm::jobs("1|RUNNING|1|n1|alpha\n2_1|PENDING|0|Priority|beta", ""),
        ..App::default()
    };
    app.merge();
    app.move_by(1);
    app.start_search();
    for c in "RUN".chars() {
        app.edit_filter(KeyCode::Char(c));
    }
    assert_eq!(app.visible.len(), 1);
    app.edit_filter(KeyCode::Char('q'));
    assert!(app.visible.is_empty());
    app.edit_filter(KeyCode::Esc);
    assert_eq!(app.selected().unwrap().id, "2_1");
    assert!(app.queue.wait().is_none());
    for text in ["2_1", "BeTa", "priority"] {
        app.filter = text.into();
        app.merge();
        assert_eq!(app.visible.len(), 1);
        assert_eq!(app.selected().unwrap().id, "2_1");
    }
}

#[test]
fn open_log_survives_a_state_filter_change() {
    let mut app = App {
        live: slurm::jobs("1|RUNNING|0|n|same\n2|RUNNING|0|n|same", ""),
        filter: "running".into(),
        ..App::default()
    };
    app.merge();
    app.reader = Some(Reader::default());
    app.preview = "first".into();
    app.live.remove(0);
    app.merge();
    assert_eq!(app.selected().unwrap().state, "ACCOUNTING");
    app.recent = slurm::history(
        "1|FAILED|1|n|2026-12-12T01:00:00|1:0|p|submit|start|limit||/dir|same",
        "",
    );
    app.merge();
    assert_eq!(app.selected().unwrap().id, "1");
    assert_eq!(app.preview, "first");
    app.reader = None;
    app.merge();
    assert_eq!(app.selected().unwrap().id, "2");
}

#[test]
fn tab_navigation_controls_resource_polling() {
    let mut app = App::new(&Config::default());
    assert_eq!(app.tab, Tab::Activity);
    for (key, expected) in [
        (KeyCode::BackTab, Tab::Resources),
        (KeyCode::Tab, Tab::Activity),
        (KeyCode::Tab, Tab::Jobs),
        (KeyCode::Tab, Tab::Resources),
        (KeyCode::Esc, Tab::Jobs),
        (KeyCode::BackTab, Tab::Activity),
    ] {
        assert!(app.handle_key(key.into()).is_continue());
        assert_eq!(app.tab, expected);
        assert_eq!(
            app.resources.nodes.refresh.pending(),
            expected == Tab::Resources
        );
    }
    let app = App::new(&Config {
        show_gpu: true,
        ..Config::default()
    });
    assert_eq!(app.tab, Tab::Resources);
    assert!(app.resources.nodes.refresh.pending());
}

#[test]
fn hidden_previews_do_not_wake_the_event_loop() {
    let mut app = App::default();
    app.log.request(Duration::ZERO);
    assert_eq!(app.next_wait(), None);
    app.show_tab(Tab::Jobs);
    assert_eq!(app.next_wait(), Some(Duration::ZERO));
    app.log.cancel();
    app.open_details();
    assert!(app.next_wait().is_some());
    app.show_tab(Tab::Activity);
    assert_eq!(app.next_wait(), None);
}

#[test]
fn quit_key_respects_search_details_and_reader() {
    let mut app = App {
        tab: Tab::Jobs,
        ..App::default()
    };
    app.live = slurm::jobs("1|RUNNING|0|n|same", "");
    app.merge();
    let quit = KeyCode::Char('q');
    for key in [
        KeyCode::Char('/'),
        quit,
        KeyCode::Esc,
        KeyCode::Enter,
        KeyCode::Char('d'),
    ] {
        assert!(app.handle_key(key.into()).is_continue());
    }
    assert!(app.details.is_some());
    assert!(app.handle_key(quit.into()).is_continue());
    assert!(app.details.is_none() && app.reader.is_some());
    assert!(app.handle_key(quit.into()).is_continue());
    assert!(app.reader.is_none());
    assert!(app.handle_key(quit.into()).is_break());
}

/// Run the same key routing as the terminal and ensure no background work is left.
fn demo_key(app: &mut App, key: KeyCode) {
    assert!(app.handle_key(key.into()).is_continue());
    app.tick_demo();
    assert!(app.next_wait().is_none());
}

#[test]
fn demo_drills_from_failure_group_to_logs_and_details() {
    use KeyCode::*;
    let mut app = App::demo();
    assert_eq!(app.activity.new_failures, 17);
    assert_eq!(app.activity.highlights.groups[0].members.len(), 12);
    for key in [Char('s'), Enter, Enter] {
        demo_key(&mut app, key);
    }
    assert_eq!(app.selected().unwrap().id, "84231_107");
    assert!(app.stderr && app.preview.contains("FileNotFoundError"));
    demo_key(&mut app, Char('e'));
    assert!(app.preview.contains("batch"));
    demo_key(&mut app, Char('d'));
    assert!(
        app.details
            .as_ref()
            .unwrap()
            .data
            .stderr
            .ends_with("84231_107.err")
    );
    demo_key(&mut app, Esc);
    demo_key(&mut app, Esc);
    assert_eq!(app.tab, super::Tab::Activity);
    assert_eq!(app.activity.selected().unwrap().id, "84231_107");
}

#[test]
fn demo_accounting_refresh_and_reset_are_session_only() {
    use crate::activity::Kind;
    let mut app = App::demo();
    assert_eq!(app.activity.counts[&Kind::Accounting], 1);
    assert!(!app.activity.incomplete);
    for _ in 0..2 {
        demo_key(&mut app, KeyCode::Char('r'));
        assert!(!app.activity.counts.contains_key(&Kind::Accounting));
        assert_eq!(app.recent.iter().filter(|job| job.id == "84190").count(), 1);
    }
    demo_key(&mut app, KeyCode::Char('C'));
    assert!(app.activity.events.is_empty() && app.activity.warning.is_empty());
    demo_key(&mut app, KeyCode::Char('T'));
    assert!(app.activity.incomplete);
    assert_eq!(app.activity.counts[&Kind::Cancelled], 1);
    assert_eq!(app.activity.new_failures, 0);
    assert_eq!(App::demo().activity.new_failures, 17);
}

#[test]
fn demo_array_filter_and_resource_usage_are_independent() {
    let mut app = App::demo();
    demo_key(&mut app, KeyCode::Tab);
    for c in "/84231_".chars() {
        demo_key(&mut app, KeyCode::Char(c));
    }
    demo_key(&mut app, KeyCode::Enter);
    assert_eq!(app.visible.len(), 128);
    demo_key(&mut app, KeyCode::Tab);
    let res = &app.resources;
    assert_eq!(res.usage.allocated.gpu, 12);
    assert_eq!(res.usage.pending.gpu, 8);
    assert_eq!(res.nodes.summary.partitions["h100"].free, 2);
    assert_eq!(res.catalog.as_ref().unwrap().limits.len(), 3);
}

#[test]
fn page_keys_shift_the_table_and_counts_move_only_the_selection() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(110, 32)).unwrap();
    for tab in [Tab::Activity, Tab::Jobs] {
        app.show_tab(tab);
        terminal
            .draw(|f| super::ui::draw(f, "DEMO", &mut app))
            .unwrap();
        let table = |app: &App| {
            if tab == Tab::Activity {
                app.activity.table
            } else {
                app.table
            }
        };
        let page = usize::from(app.list_page);
        assert!(page > 5);
        demo_key(&mut app, KeyCode::PageDown);
        terminal
            .draw(|f| super::ui::draw(f, "DEMO", &mut app))
            .unwrap();
        assert_eq!(table(&app).offset(), page);
        assert_eq!(table(&app).selected(), Some(page));
        demo_key(&mut app, KeyCode::PageUp);
        assert_eq!(table(&app).offset(), 0);
        for c in "12j5k".chars() {
            demo_key(&mut app, KeyCode::Char(c));
        }
        assert_eq!(table(&app).selected(), Some(7));
    }
}

#[test]
fn counts_cancel_clamp_and_do_not_consume_search_text() {
    use KeyCode::*;
    let mut app = App::demo();
    demo_key(&mut app, Tab);
    for c in "99999999999j".chars() {
        demo_key(&mut app, Char(c));
    }
    assert_eq!(app.table.selected(), Some(app.visible.len() - 1));
    demo_key(&mut app, Char('5'));
    demo_key(&mut app, Esc);
    demo_key(&mut app, Char('k'));
    assert_eq!(app.table.selected(), Some(app.visible.len() - 2));
    for c in "/84231_1".chars() {
        demo_key(&mut app, Char(c));
    }
    assert_eq!(app.filter, "84231_1");
    assert_eq!(app.count, 0);
    demo_key(&mut app, Esc);
    demo_key(&mut app, Enter);
    for c in "/5j".chars() {
        demo_key(&mut app, Char(c));
    }
    assert_eq!(app.count, 0);
    assert!(
        app.reader
            .as_ref()
            .unwrap()
            .view
            .find
            .as_ref()
            .unwrap()
            .prompt()
            .to_string()
            .contains("/5j")
    );
}

fn ctrl(app: &mut App, c: char) {
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
            .is_continue()
    );
}

#[test]
fn vim_navigation_uses_visible_rows_and_keeps_g_local_to_each_tab() {
    use KeyCode::{Char, Esc};
    let mut app = App::demo();
    app.list_page = 10;
    ctrl(&mut app, 'd');
    assert_eq!(app.activity.table.selected(), Some(5));
    demo_key(&mut app, Char('g'));
    assert_eq!(app.tab, Tab::Activity);
    demo_key(&mut app, Esc);
    assert!(!app.pending_g);
    demo_key(&mut app, KeyCode::Tab);
    ctrl(&mut app, 'f');
    assert_eq!(app.table.offset(), 10);
    for (key, row) in [('L', 19), ('H', 10), ('M', 14)] {
        demo_key(&mut app, Char(key));
        assert_eq!(app.table.selected(), Some(row));
    }
    ctrl(&mut app, 'e');
    assert_eq!(app.table.offset(), 11);
    assert_eq!(app.table.selected(), Some(14));
    assert!(app.details.is_none());
    ctrl(&mut app, 'y');
    ctrl(&mut app, 'b');
    assert_eq!(app.table.selected(), Some(4));
    demo_key(&mut app, Char('G'));
    assert_eq!(app.table.selected(), Some(app.visible.len() - 1));
    demo_key(&mut app, Char('g'));
    assert_eq!(app.tab, Tab::Jobs);
    demo_key(&mut app, Char('g'));
    assert_eq!(app.table.selected(), Some(0));
    demo_key(&mut app, KeyCode::Tab);
    app.resources.bottom = 20;
    app.resources.page = 9;
    ctrl(&mut app, 'd');
    assert_eq!(app.resources.offset, 4);
    for _ in 0..2 {
        demo_key(&mut app, Char('g'));
    }
    assert_eq!(app.tab, Tab::Resources);
    assert_eq!(app.resources.offset, 0);
}

#[test]
fn vim_scrolling_targets_details_and_reader_without_triggering_plain_keys() {
    let mut app = App::demo();
    demo_key(&mut app, KeyCode::Tab);
    app.details = Some(DetailView {
        page: 9,
        bottom: 20,
        ..Default::default()
    });
    ctrl(&mut app, 'd');
    assert_eq!(app.details.as_ref().unwrap().scroll, 4);
    app.details = None;
    app.preview = "gg in the log".into();
    app.reader = Some(Reader {
        page: 8,
        bottom: 30,
        ..Default::default()
    });
    ctrl(&mut app, 'u');
    assert_eq!(app.reader.as_ref().unwrap().paused.as_ref().unwrap().0, 26);
    for _ in 0..2 {
        demo_key(&mut app, KeyCode::Char('g'));
    }
    assert_eq!(app.reader.as_ref().unwrap().paused.as_ref().unwrap().0, 0);
    demo_key(&mut app, KeyCode::Char('G'));
    assert!(app.reader.as_ref().unwrap().paused.is_none());
    for c in "/gg".chars() {
        demo_key(&mut app, KeyCode::Char(c));
    }
    ctrl(&mut app, 'd');
    assert!(!app.pending_g);
    assert!(
        app.reader
            .as_ref()
            .unwrap()
            .view
            .find
            .as_ref()
            .unwrap()
            .prompt()
            .to_string()
            .contains("/gg▏")
    );
    demo_key(&mut app, KeyCode::Esc);
    demo_key(&mut app, KeyCode::Esc);
    for c in "/gg".chars() {
        demo_key(&mut app, KeyCode::Char(c));
    }
    ctrl(&mut app, 'e');
    assert_eq!(app.filter, "gg");
}

#[test]
fn accounting_event_reuses_paths_for_the_observed_submission() {
    let mut app = App::default();
    app.activity.queue_at = 100_000;
    app.activity.history_at = 100_000;
    app.live = slurm::queue(
        "--timed--\n11|RUNNING|1|n|a|q|cpu=1|99000|99100||N/A|job1\n22|RUNNING|1|n|a|q|cpu=1|99010|99110||N/A|job2",
        "",
    )
    .0;
    app.merge();
    app.activity.update(&app.live, &[], None);
    let observed = app.live.pop().unwrap();
    app.paths.confirm(&observed, false, "/logs/22.out", 100_000);
    assert_eq!(app.selected().unwrap().id, "11");

    // A different job was selected when 22 left the queue, so no live
    // Jobs row can provide its identity when Activity opens it.
    app.activity.queue_at += 15;
    app.activity.history_at += 15;
    app.merge();
    app.activity.update(&app.live, &[], None);
    assert_eq!(
        app.activity.selected().unwrap().kind,
        crate::activity::Kind::Accounting
    );
    assert!(app.handle_key(KeyCode::Enter.into()).is_continue());
    let job = app.selected().unwrap();
    assert_eq!(job.id, "22");
    assert_eq!(job.state, "ACCOUNTING");
    assert_eq!(job.submitted, observed.submitted);
    assert_eq!(job.started, observed.started);
    assert_eq!(
        app.paths.get(job).and_then(|paths| paths.stream(false)),
        Some("/logs/22.out"),
    );
    let unverified = Job {
        submitted: 0,
        ..job.clone()
    };
    assert!(app.paths.get(&unverified).is_none());
}

#[test]
fn losing_queue_timestamp_preserves_the_reading_position_not_the_cache_key() {
    let known = |submit| {
        slurm::queue(
            &format!("--timed--\n22|RUNNING|1|n|a|q|cpu=1|{submit}|99110||N/A|job"),
            "",
        )
        .0
    };
    for expanded in [false, true] {
        let mut app = App::default();
        app.replace(known(99010));
        let observed = app.selected().unwrap().clone();
        app.paths.confirm(&observed, false, "/logs/22.out", 100_000);
        app.preview = "later output".into();
        app.preview_reader.paused = Some((2, "old lines".into()));
        if expanded {
            app.reader = Some(std::mem::take(&mut app.preview_reader));
        }
        app.open_details();
        let frozen = |app: &App| {
            assert_eq!(
                app.reader.as_ref().unwrap_or(&app.preview_reader).paused,
                Some((2, "old lines".into())),
            );
            assert_eq!(app.preview, "later output");
        };

        // A fallback row can omit a timestamp. Do not turn it into a
        // trusted identity or replace the frozen reader with a new one.
        app.replace(slurm::jobs("22|RUNNING|2|n|job", ""));
        frozen(&app);
        assert_eq!(app.selected().unwrap().submitted, 0);
        assert!(app.paths.get(app.selected().unwrap()).is_none());

        app.replace(known(99010));
        frozen(&app);

        // Repeated timestamp-free rows must not erase knowledge of the
        // earlier submission. A later confirmed different run resets it.
        for _ in 0..2 {
            app.replace(slurm::jobs("22|RUNNING|2|n|job", ""));
            frozen(&app);
        }
        app.details.as_mut().unwrap().data.stdout = "/logs/22.out".into();
        app.replace(known(99020));
        assert!(
            app.reader
                .as_ref()
                .unwrap_or(&app.preview_reader)
                .paused
                .is_none()
        );
        assert!(app.preview.is_empty());
        assert!(app.log.wait().is_some());
        assert!(app.details.as_ref().unwrap().data.stdout.is_empty());
        assert!(app.paths.get(app.selected().unwrap()).is_none());
    }
}

fn app_with_failure_event() -> App {
    let mut app = App::default();
    app.activity.queue_at = 100_000;
    app.activity.history_at = 100_000;
    app.activity.update(&[], &[], None);
    app.live = slurm::queue(
        "--timed--\n21|RUNNING|1|n|a|q|cpu=1|100050|100060||N/A|trial",
        "",
    )
    .0;
    app.activity.queue_at = 100_080;
    app.live[0].queue_at = 100_080;
    app.merge();
    app.activity.history_at = 100_090;
    app.recent = slurm::history(
        "21|FAILED|1|n|100085|1:0|p|100050|100060|1||/work|trial",
        "",
    );
    app.merge();
    app.activity.filter = Some(crate::activity::Kind::Failed);
    app.activity.update(&app.live, &app.recent, None);
    assert_eq!(
        app.activity.selected().unwrap().kind,
        crate::activity::Kind::Failed
    );
    app
}

#[test]
fn failed_event_uses_exact_accounting_evidence_until_returning_to_activity() {
    let mut app = app_with_failure_event();
    app.filter = "trial".into();
    assert_eq!(app.selected().unwrap().state, "RUNNING");
    assert!(app.handle_key(KeyCode::Enter.into()).is_continue());
    assert_eq!(app.tab, Tab::Jobs);
    for _ in 0..2 {
        let job = app.selected().unwrap();
        assert_eq!(job.state, "FAILED");
        assert_eq!(job.exit, "1:0");
        assert!(app.stderr);
        app.merge();
    }

    assert!(app.handle_key(KeyCode::Esc.into()).is_continue());
    assert_eq!(app.tab, Tab::Activity);
    assert_eq!(app.filter, "trial");
    assert!(app.handle_key(KeyCode::Tab.into()).is_continue());
    assert_eq!(app.selected().unwrap().state, "RUNNING");
    assert!(!app.stderr);
}

#[test]
fn failed_event_does_not_open_a_reused_or_ambiguous_job_id() {
    for case in 0..6 {
        let mut app = app_with_failure_event();
        match case {
            0 => app.live[0].submitted = 100_088,
            1 => app.live[0].submitted = 0,
            2 => app.live[0].started = 100_087,
            3 => app.live[0].queue_at = app.recent[0].ended,
            4 => app.recent.clear(),
            5 => {
                app.live.clear();
                // The only candidate has the same ID and end time but not the
                // submission whose failure was selected.
                app.recent[0].submitted += 1;
            }
            _ => unreachable!(),
        }
        assert!(app.handle_key(KeyCode::Enter.into()).is_continue());
        assert_eq!(app.tab, Tab::Activity, "condition {case}");
        assert!(app.inspection.is_none());
    }
}

#[test]
fn conflicting_later_queue_row_ends_the_historical_inspection() {
    let mut app = app_with_failure_event();
    assert!(app.handle_key(KeyCode::Char('d').into()).is_continue());
    assert_eq!(app.selected().unwrap().state, "FAILED");
    app.details.as_mut().unwrap().data.stdout = "/older/run.out".into();
    app.live[0].submitted = 100_088;
    app.live[0].started = 100_089;
    app.activity.queue_at = 100_095;
    app.merge();
    assert_eq!(app.tab, Tab::Activity);
    assert!(app.details.is_none());
    assert!(app.inspection.is_none());
    assert_eq!(app.selected().unwrap().submitted, 100_088);
    assert!(app.handle_key(KeyCode::Enter.into()).is_continue());
    assert_eq!(app.tab, Tab::Activity);
}

#[test]
fn ending_a_job_replaces_the_inflight_tail_without_breaking_paused_reading() {
    use ratatui::{Terminal, backend::TestBackend};
    use std::{process::Command, thread, time::Instant};

    let mut app = App {
        live: slurm::queue(
            "--timed--\n21|RUNNING|1|n|a|q|cpu=1|100050|100060||N/A|trial",
            "",
        )
        .0,
        ..App::default()
    };
    app.merge();
    app.show_tab(Tab::Jobs);
    assert!(app.handle_key(KeyCode::Enter.into()).is_continue());
    app.preview = (0..25).map(|i| format!("old output {i}\n")).collect();
    let mut terminal = Terminal::new(TestBackend::new(90, 20)).unwrap();
    terminal
        .draw(|frame| ui::draw(frame, "offline", &mut app))
        .unwrap();
    assert!(app.handle_key(KeyCode::Home.into()).is_continue());
    assert_eq!(app.reader.as_ref().unwrap().paused.as_ref().unwrap().0, 0);

    // An earlier tail is still running when accounting confirms the job ended.
    app.log.request(Duration::ZERO);
    assert!(
        app.log
            .poll(0, || {
                let mut sleep = Command::new("sleep");
                sleep.arg("10");
                slurm::Query::local(sleep)
            })
            .is_none()
    );
    assert!(app.log.wait().unwrap() > Duration::ZERO);
    app.live.clear();
    app.merge();
    app.recent = slurm::history(
        "21|FAILED|1|n|100085|1:0|p|100050|100060|1||/work|trial",
        "",
    );
    app.merge();
    assert_eq!(app.log.wait(), Some(Duration::ZERO));
    assert!(!app.stderr);

    // Supply a local response for the already scheduled read. Tick consumes
    // it through the same polling and rendering paths as the real dashboard.
    assert!(
        app.log
            .poll(0, || {
                let mut printf = Command::new("printf");
                printf.arg("cached\nlast line\n");
                slurm::Query::local(printf)
            })
            .is_none()
    );
    let connection = slurm::Connection::new("offline-test").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while app.preview != "last line\n" && Instant::now() < deadline {
        app.tick(&connection, &Config::default());
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(app.preview, "last line\n");
    let mut screen = |app: &mut App| {
        terminal
            .draw(|frame| ui::draw(frame, "offline", app))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    assert!(screen(&mut app).contains("old output 0"));
    assert!(!screen(&mut app).contains("last line"));
    assert!(app.handle_key(KeyCode::Char('G').into()).is_continue());
    assert!(screen(&mut app).contains("last line"));
    assert!(app.log.wait().is_none());
}

#[test]
fn leaving_jobs_requeues_running_reads_without_losing_snapshots() {
    let mut app = App::default();
    app.show_tab(Tab::Jobs);
    app.preview = "previous".into();
    app.open_details();
    app.log.request(Duration::ZERO);
    for refresh in [&mut app.log, &mut app.details.as_mut().unwrap().refresh] {
        refresh.request(Duration::ZERO);
        assert!(
            refresh
                .poll(0, || {
                    let mut cmd = std::process::Command::new("sleep");
                    cmd.arg("30");
                    slurm::Query::local(cmd)
                })
                .is_none()
        );
    }
    app.show_tab(Tab::Resources);
    assert_eq!(app.preview, "previous");
    app.show_tab(Tab::Jobs);
    for refresh in [&app.log, &app.details.as_ref().unwrap().refresh] {
        assert_eq!(refresh.wait(), Some(Duration::ZERO));
    }
}

#[test]
fn filtering_after_refresh_maps_visible_rows_to_current_jobs() {
    let mut app = App {
        live: slurm::jobs("1|RUNNING|1|n|alpha\n2|RUNNING|1|n|beta", ""),
        ..Default::default()
    };
    app.merge();
    app.start_search();
    app.edit_filter(KeyCode::Char('b'));
    assert_eq!(app.selected().unwrap().id, "2");
    app.live.reverse();
    app.merge();
    app.edit_filter(KeyCode::Backspace);
    assert_eq!(app.selected().unwrap().id, "2");
    app.edit_filter(KeyCode::Esc);
    assert_eq!(app.selected().unwrap().id, "1");
    assert_eq!(app.table.selected(), Some(1));
}
