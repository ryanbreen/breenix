// Drop a target as soon as it exits or the PID acquires a new start time.
pub fn wait<T: Copy>(
    mut targets: Vec<(T, i128)>,
    mut probe: impl FnMut(T) -> std::io::Result<Option<i128>>,
    mut tick: impl FnMut(),
) -> std::io::Result<()> {
    while !targets.is_empty() {
        let mut i = 0;
        while i < targets.len() {
            let (pid, start) = targets[i];
            if probe(pid)? == Some(start) {
                i += 1;
            } else {
                targets.swap_remove(i);
            }
        }
        if !targets.is_empty() {
            tick();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_every_original_process() {
        let mut probes = vec![];
        let mut rounds = 0;
        wait(
            vec![(41, 100), (42, 101)],
            |pid| {
                probes.push(pid);
                Ok(match probes.len() {
                    1 => Some(100),
                    2 => Some(102), // another process now holds 42
                    _ => None,
                })
            },
            || rounds += 1,
        )
        .unwrap();
        assert_eq!(probes, [41, 42, 41]);
        assert_eq!(rounds, 1);
    }

    #[test]
    fn probe_errors_are_not_exits() {
        let result = wait(
            vec![(41, 100)],
            |_| Err(std::io::Error::other("probe")),
            || panic!(),
        );
        assert!(result.is_err());
    }
}
