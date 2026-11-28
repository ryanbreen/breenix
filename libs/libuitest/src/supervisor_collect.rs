use super::{
    io, startup_phase_record, teardown, Accounting, BTreeMap, Channel, Devices, Evidence, Fd,
    Output, Ownership, Request, SessionEnvironment, Span,
};

pub(super) struct Finish<'a> {
    pub(super) output: &'a mut BTreeMap<u64, Output>,
    pub(super) channel: &'a mut Channel,
    pub(super) evidence: &'a mut Evidence,
    pub(super) startup_record: &'a mut Option<String>,
    pub(super) environment: &'a mut Option<SessionEnvironment>,
    pub(super) stopped: bool,
    pub(super) compositor: Option<u64>,
    pub(super) init_desktop: bool,
    pub(super) ownership: &'a mut Ownership,
    pub(super) devices: &'a mut Option<Devices>,
}

pub(super) fn finish(request: Request, state: Finish<'_>) -> Result<String, String> {
    let Finish {
        output,
        channel,
        evidence,
        startup_record,
        environment,
        stopped,
        compositor,
        init_desktop,
        ownership,
        devices,
    } = state;
    let record = if let Request::Collect(trigger) = request {
        let suite = std::env::var("BREENIX_COLLECT_SUITE").map_err(|e| e.to_string())?;
        let case = std::env::var("BREENIX_COLLECT_CASE").map_err(|e| e.to_string())?;
        Accounting::new(&suite, &case, &[], true)?;
        let stderr = output
            .iter()
            .map(|(&pid, app)| (pid, app.ring.dropped(), app.ring.bytes()))
            .collect::<Vec<_>>();
        let record = evidence.collect(&suite, &case, trigger, &stderr);
        Some(record)
    } else {
        None
    };
    // The supervisor owns an independent transcript. Successful
    // starts may already have removed their private configuration.
    if let Some(line) = startup_record
        .take()
        .or_else(|| startup_phase_record(environment, record.is_some()))
    {
        let _ = io::write(Fd::STDOUT, line.as_bytes());
    }
    if !stopped {
        teardown(
            channel,
            output,
            false,
            compositor,
            init_desktop,
            ownership,
            devices,
        )?;
    }
    let delete_span = Span::new("discard-root-delete");
    if let Some(config) = environment.take() {
        std::fs::remove_dir_all(config.config_root()).map_err(|e| e.to_string())?;
    }
    drop(delete_span);
    let remnants_span = Span::new("discard-remnants");
    evidence.release_remnants();
    drop(remnants_span);
    Ok(format!("{}done\n", record.unwrap_or_default()))
}
