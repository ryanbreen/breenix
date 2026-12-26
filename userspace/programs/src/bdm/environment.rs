//! The environment a desktop session starts with. No variable of bdm's own environment
//! is inherited: the login environment (HOME, USER, LOGNAME, SHELL, and PATH, as
//! login gives them) plus the session's own variables.

/// The directory under `/run/user` that holds a session's runtime files.
pub fn runtime_dir(uid: u32) -> String {
    format!("/run/user/{uid}")
}

/// `login` (the shared login environment, `bu_login::session::login_environment`)
/// followed by MAIL, `BREENIX_SESSION=desktop`, `BREENIX_RUNTIME_DIR`, and those of
/// `system` (`bu_login::session::system_variables`): the locale and, where no file says it,
/// the time zone. A variable `login` already sets is not set twice.
pub fn session(login: Vec<String>, name: &str, uid: u32, system: &[(String, String)]) -> Vec<String> {
    let mut environment = login;
    let added = [
        format!("MAIL=/var/mail/{name}"),
        "BREENIX_SESSION=desktop".to_owned(),
        format!("BREENIX_RUNTIME_DIR={}", runtime_dir(uid)),
    ];
    for variable in added.into_iter().chain(system.iter().map(|(name, value)| format!("{name}={value}"))) {
        let key = variable.split('=').next().unwrap_or("");
        if !environment.iter().any(|set| set.split('=').next() == Some(key)) {
            environment.push(variable);
        }
    }
    environment
}
