//! Validate the latest visible scene and retain the first terminal's prompt receipt.
use super::*;

pub(in super::super) fn request_first_terminal(
    watchers: &mut prompt_watch::Watchers,
    queue: &mut ValidationQueue<PresentedScene>,
    windows: &[Window],
    first_new_order: u32,
    strict_startup: bool,
) {
    if strict_startup || first_new_order != 0 {
        return;
    }
    for win in windows
        .iter()
        .filter(|w| w.creation_order == 0 && &w.title[..w.title_len] == b"Terminal")
    {
        match watchers.attach(win.window_id) {
            Ok(()) => queue.request(win.window_id, monotonic_ms().unwrap_or(0)),
            Err(error) => print!(
                "[bwm] terminal prompt check FAILED: window {}: attach tree reader: {error}\n",
                win.window_id
            ),
        }
    }
}

/// How many composed frames a client's first-frame check may find it had committed again
/// before that check is reported failed.
pub(in super::super) const CHECK_MOVED_LIMIT: u32 = 200;

/// Report a complete scanout comparison for a newly shown or resized client.
fn report_check(id: u64, result: &Result<u64, CheckError>) {
    match result {
        Ok(pixels) => print!(
            "[bwm] composited client frame: window {} on screen, {} pixels exact\n",
            id, pixels
        ),
        Err(CheckError::Moved(e)) | Err(CheckError::Failed(e)) => {
            print!("[bwm] client frame check FAILED: window {}: {}\n", id, e)
        }
    }
}

pub(in super::super) fn run_deferred_check(
    queue: &mut ValidationQueue<PresentedScene>,
    gpu: &mut Compositor,
    windows: &mut [Window],
    poll_fds: &mut [io::PollFd],
    resizing: bool,
    strict_startup: bool,
) {
    if resizing {
        return;
    }

    let now = monotonic_ms().unwrap_or(0);
    let shown = queue
        .scene()
        .map(|scene| gpu.shown_clients(&scene.layers, cursor_pointer(scene.pointer)))
        .unwrap_or_default();
    if !strict_startup {
        if let Some((scene, id, commit)) = queue.next_prompt_if_idle(
            |id| {
                (shown.iter().any(|(shown, _)| *shown == id)
                    && windows
                        .iter()
                        .any(|w| w.window_id == id && now >= w.check_after_ms))
                .then(|| gpu.sampled_commit(id))
                .flatten()
            },
            || validation_idle(poll_fds),
        ) {
            let area = [
                0,
                0,
                gpu.desktop.width() as u32,
                gpu.desktop.height() as u32,
            ];
            let result = measure_check(|| {
                gpu.check_area(id, &scene.layers, cursor_pointer(scene.pointer), area, true)
            });
            let pixels = result
                .as_ref()
                .map(|(pixels, _)| *pixels)
                .map_err(|e| match e {
                    CheckError::Moved(reason) => CheckError::Moved(reason.clone()),
                    CheckError::Failed(reason) => CheckError::Failed(reason.clone()),
                });
            if let Some(win) = windows.iter_mut().find(|w| w.window_id == id) {
                let finished = match &pixels {
                    Ok(_) => true,
                    Err(CheckError::Moved(_)) => {
                        win.check_moved += 1;
                        win.check_moved >= CHECK_MOVED_LIMIT
                    }
                    Err(CheckError::Failed(_)) => true,
                };
                if matches!(pixels, Err(CheckError::Failed(_))) || (!win.frame_checked && finished)
                {
                    win.frame_checked = true;
                    queue.complete(id);
                    report_check(id, &pixels);
                }
            }
            let mut row = None;
            let (status, reason) = match result {
                Ok((pixels, Some((captured, bytes)))) if captured == commit => {
                    match libbui::tree::Tree::parse(&bytes) {
                        Ok(tree) if tree.root.role != libbui::tree::Role::Terminal => (
                            validation::PromptCheck::Failed,
                            "captured root is not a terminal".into(),
                        ),
                        Ok(tree) => match frame_text::cursor_row(&tree) {
                            Some((index, text)) if text.starts_with("bsh />") => {
                                row = Some((
                                    pixels,
                                    index,
                                    serde_json::to_string(text).expect("JSON string"),
                                ));
                                (validation::PromptCheck::Text, String::new())
                            }
                            Some(_) => (
                                validation::PromptCheck::Empty,
                                "terminal cursor row has no shell prompt".into(),
                            ),
                            None => (
                                validation::PromptCheck::Empty,
                                "terminal cursor row is unavailable".into(),
                            ),
                        },
                        Err(reason) => (
                            validation::PromptCheck::Empty,
                            format!("invalid captured tree: {reason}"),
                        ),
                    }
                }
                Ok((_, Some(_))) => (
                    validation::PromptCheck::Moved,
                    "captured commit differs from the sampled commit".into(),
                ),
                Ok((_, None)) => (
                    validation::PromptCheck::Empty,
                    "capture returned no subject tree".into(),
                ),
                Err(CheckError::Moved(reason)) => (validation::PromptCheck::Moved, reason),
                Err(CheckError::Failed(reason)) => (validation::PromptCheck::Failed, reason),
            };
            match queue.prompt_result(id, commit, status, CHECK_MOVED_LIMIT) {
                Some(Ok(commit)) => {
                    if let Some((pixels, index, text)) = row {
                        print!("[bwm] terminal prompt read back: window {id}, commit {commit}, {pixels} pixels exact, row {index} text {text}\n");
                    }
                }
                Some(Err(())) => {
                    print!("[bwm] terminal prompt check FAILED: window {id}: {reason}\n")
                }
                None => {}
            }
            return;
        }
    }
    let Some((scene, unchecked)) = queue.next_if_idle(
        |id| {
            shown.iter().any(|(shown, _)| *shown == id)
                && windows
                    .iter()
                    .any(|w| w.window_id == id && now >= w.check_after_ms)
        },
        || validation_idle(poll_fds),
    ) else {
        return;
    };
    let next = unchecked.iter().copied().min_by_key(|id| {
        windows
            .iter()
            .find(|w| w.window_id == *id)
            .map_or(0, |w| w.check_moved)
    });
    let id = next.unwrap_or(0);
    let result = measure_check(|| {
        gpu.check_while(id, &scene.layers, cursor_pointer(scene.pointer), || {
            for fd in poll_fds.iter_mut() {
                fd.revents = 0;
            }
            matches!(io::poll(poll_fds, 0), Ok(0)) && poll_fds.iter().all(|fd| fd.revents == 0)
        })
    });
    let Some(result) = result else {
        queue.retry(&unchecked);
        return;
    };
    if result.is_ok() {
        // Harvested from 097962f6: the full-scene comparison includes the
        // shown sources, so its successful result also serves these clients.
        for checked in unchecked {
            if let Some(win) = windows.iter_mut().find(|w| w.window_id == checked) {
                win.frame_checked = true;
            }
            queue.complete(checked);
            report_check(checked, &result);
        }
    } else if next.is_some() {
        let retry = match (&result, windows.iter_mut().find(|w| w.window_id == id)) {
            (Err(CheckError::Moved(_)), Some(win)) => {
                win.check_moved += 1;
                win.check_moved < CHECK_MOVED_LIMIT
            }
            _ => false,
        };
        if !retry {
            if let Some(win) = windows.iter_mut().find(|w| w.window_id == id) {
                win.frame_checked = true;
            }
            queue.complete(id);
            report_check(id, &result);
        }
    } else if matches!(result, Err(CheckError::Failed(_))) {
        report_check(0, &result);
    }
}

pub(in super::super) fn expire_prompt_checks(
    queue: &mut ValidationQueue<PresentedScene>,
    now_ms: u64,
) {
    for id in queue.expire_prompts(now_ms) {
        print!(
            "[bwm] terminal prompt check FAILED: window {id}: no prompt verdict within {} ms\n",
            validation::PROMPT_TIMEOUT_MS
        );
    }
}
