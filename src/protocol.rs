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
    },
    Devices,
    Trust {
        device: String,
        enabled: bool,
    },
    Begin {
        target: String,
        unattended: bool,
        #[serde(default)]
        camera: bool,
    },
    Pending,
    Decide {
        id: String,
        accept: bool,
    },
    Session {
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
    Ice {
        id: String,
    },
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

#[derive(Serialize, Deserialize)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}
