//! A background job's result, and what cancelling does to it.
use std::sync::mpsc::channel;
use std::time::Duration;

use breengel::job::Job;

/// Wait until the job's thread has handed its result over, without taking it.
fn finished(done: &std::sync::mpsc::Receiver<()>) {
    // The closure's sender goes when the closure returns.
    while done.recv().is_ok() {}
    std::thread::sleep(Duration::from_millis(50));
}

#[test]
fn a_cancelled_job_delivers_nothing() {
    // One that is still working: it hears of it.
    let (go, wait) = channel::<()>();
    let (tell, heard) = channel();
    let mut job = Job::start("working", move |worker| {
        let _ = wait.recv();
        let _ = tell.send(worker.cancelled());
        7
    })
    .unwrap();
    assert!(job.running() && job.poll().is_none());
    job.cancel();
    go.send(()).unwrap();
    assert_eq!(heard.recv(), Ok(true));
    assert!(!job.running() && job.poll().is_none());

    // One whose result was there to take.
    let (tell, done) = channel::<()>();
    let mut job = Job::start("done", move |_| drop(tell)).unwrap();
    finished(&done);
    job.cancel();
    assert!(job.poll().is_none());
}

#[test]
fn a_job_gives_its_progress_and_its_result_once() {
    let mut job = Job::start("scan", |worker| {
        worker.progress(2, 3);
        "fonts"
    })
    .unwrap();
    let result = loop {
        if let Some(result) = job.poll() {
            break result;
        }
        std::thread::yield_now();
    };
    assert_eq!((result.ok(), job.progress(), job.running()), (Some("fonts"), Some((2, 3)), false));
    assert!(job.poll().is_none());
}
