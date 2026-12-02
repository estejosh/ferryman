//! Build-time product distribution endpoints. Set the corresponding FERRYMAN_*
//! environment variable before building to use a different distribution.

pub const INSTALL_URL: &str = match option_env!("FERRYMAN_INSTALL_URL") {
    Some(value) => value,
    None => "https://github.com/estejosh/ferryman",
};
pub const RELEASES_URL: &str = match option_env!("FERRYMAN_RELEASES_URL") {
    Some(value) => value,
    None => "https://github.com/estejosh/ferryman/releases/latest",
};
pub const INSTALL_SH_URL: &str = match option_env!("FERRYMAN_INSTALL_SH_URL") {
    Some(value) => value,
    None => "https://raw.githubusercontent.com/estejosh/ferryman/main/scripts/install.sh",
};
pub const INSTALL_PS1_URL: &str = match option_env!("FERRYMAN_INSTALL_PS1_URL") {
    Some(value) => value,
    None => "https://raw.githubusercontent.com/estejosh/ferryman/main/scripts/install.ps1",
};
pub const JOIN_SH_URL: &str = match option_env!("FERRYMAN_JOIN_SH_URL") {
    Some(value) => value,
    None => "https://raw.githubusercontent.com/estejosh/ferryman/main/scripts/join.sh",
};
pub const JOIN_PS1_URL: &str = match option_env!("FERRYMAN_JOIN_PS1_URL") {
    Some(value) => value,
    None => "https://raw.githubusercontent.com/estejosh/ferryman/main/scripts/join.ps1",
};
pub const RELEASE_API_URL: &str = match option_env!("FERRYMAN_RELEASE_API_URL") {
    Some(value) => value,
    None => "https://api.github.com/repos/estejosh/ferryman/releases/latest",
};
pub const RELEASE_DOWNLOAD_URL: &str = match option_env!("FERRYMAN_RELEASE_DOWNLOAD_URL") {
    Some(value) => value,
    None => "https://github.com/estejosh/ferryman/releases/download",
};
pub const LICENSE_URL: &str = match option_env!("FERRYMAN_LICENSE_URL") {
    Some(value) => value,
    None => "https://github.com/estejosh/ferryman/blob/main/LICENSE",
};
pub const ISSUES_URL: &str = match option_env!("FERRYMAN_ISSUES_URL") {
    Some(value) => value,
    None => "https://github.com/estejosh/ferryman/issues/new/choose",
};

/// Public support contact, configurable when building Ferryman.
pub const SUPPORT_CONTACT: &str = match option_env!("FERRYMAN_SUPPORT_CONTACT") {
    Some(value) => value,
    None => "hello@fungibility.group",
};
