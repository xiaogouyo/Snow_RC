use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Guest {
        name: String,
    },
    IssueCode,
    CreateInvitation {
        verification: Option<String>,
        #[serde(default)]
        replace_pending: bool,
    },
    CancelCode,
    JoinCode {
        code: String,
        #[serde(default)]
        camera: bool,
    },
    Register {
        email: String,
        password: String,
        #[serde(default)]
        code: String,
    },
    Login {
        email: String,
        password: String,
        name: String,
        #[serde(default)]
        installation: Option<String>,
        #[serde(default)]
        previous: Option<Credentials>,
    },
    Devices,
    BindInstallation { installation: String },
    /// Same-account device removal. Used by uninstall-revoke and by the device
    /// list on another machine when the old install is already gone.
    RevokeDevice { device: String },
    Trust {
        device: String,
        enabled: bool,
        #[serde(default)]
        camera: bool,
    },
    Begin {
        target: String,
        #[serde(default)]
        prefer_grant: bool,
        unattended: bool,
        #[serde(default)]
        camera: bool,
    },
    Pending {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ready: Option<Receiver>,
    },
    Decide {
        id: String,
        accept: bool,
        #[serde(default)]
        h264: bool,
    },
    Session {
        id: String,
    },
    /// Host-only check used by the privileged input agent. Never grants access.
    InputPermission {
        id: String,
    },
    Offer {
        id: String,
        sdp: String,
    },
    Answer {
        id: String,
        sdp: String,
    },
    End {
        id: String,
    },
    AllowReconnect {
        id: String,
        control: bool,
    },
    Reconnect {
        id: String,
    },
    Suspend {
        id: String,
    },
    PrepareUpdate,
    UpdateWindow {
        id: String,
    },
    Ice {
        id: String,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Receiver {
    Desktop,
    Camera,
    Disabled,
}

#[derive(Serialize, Deserialize)]
pub struct AssistanceCode {
    pub code: String,
    pub valid_for: u64,
}

pub fn valid_verification(value: &str) -> bool {
    value.len() == 8 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub online: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Credentials {
    pub device: String,
    pub token: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Approved,
    Closed,
}

#[derive(Serialize, Deserialize)]
pub struct Session {
    /// Server-bound short-lived continuation of the exact prior permission.
    #[serde(default)]
    pub resume_control: Option<bool>,
    #[serde(default)]
    pub h264: bool,
    pub id: String,
    pub caller: String,
    pub target: String,
    pub unattended: bool,
    #[serde(default)]
    pub camera: bool,
    #[serde(default)]
    pub invitation: bool,
    pub status: Status,
    pub offer: Option<String>,
    pub answer: Option<String>,
}

impl Session {
    pub fn pending_camera_grant_for(&self, receiver: &str) -> bool {
        self.status == Status::Pending
            && self.camera
            && self.unattended
            && !self.invitation
            && self.target == receiver
            && self.caller != receiver
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_receiver_requires_a_pending_grant_for_this_target() {
        let mut s = Session {
            resume_control: None,
            h264: false,
            id: "session".into(),
            caller: "viewer".into(),
            target: "host".into(),
            unattended: true,
            camera: true,
            invitation: false,
            status: Status::Pending,
            offer: None,
            answer: None,
        };
        assert!(s.pending_camera_grant_for("host"));
        assert!(!s.pending_camera_grant_for("viewer"));
        s.invitation = true;
        assert!(!s.pending_camera_grant_for("host"));
        s.invitation = false;
        s.unattended = false;
        assert!(!s.pending_camera_grant_for("host"));
        s.unattended = true;
        s.status = Status::Closed;
        assert!(!s.pending_camera_grant_for("host"));
    }
}

#[derive(Serialize, Deserialize)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}
