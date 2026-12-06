#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Requesting,
    Approval,
    AuthorizedHost,
    Negotiating,
    Picture,
    Connected,
    Reconnecting,
    Failed,
    Ended,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Requesting => "正在联系服务器",
            Self::AuthorizedHost => "正在连接已授权设备",
            Self::Approval => "等待对方确认",
            Self::Negotiating => "正在建立安全连接",
            Self::Picture => "等待对方共享画面",
            Self::Connected => "媒体通道已连接",
            Self::Reconnecting => "正在重连，请保留窗口",
            Self::Failed => "连接失败",
            Self::Ended => "会话已结束",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub code: &'static str,
    pub title: &'static str,
    pub reason: &'static str,
    pub suggestion: &'static str,
    pub stage: Stage,
}

pub fn diagnose(error: &anyhow::Error, stage: Stage) -> Diagnostic {
    if let Some(denied) = error.downcast_ref::<crate::AuthorizationDenied>() {
        return Diagnostic {
            code: if stage == Stage::Requesting {
                "RC-104"
            } else {
                "RC-105"
            },
            title: "请求未获授权",
            reason: "协调服务器拒绝了此次请求（403）。",
            suggestion: denied.0,
            stage,
        };
    }
    let value = format!("{error:#}").to_lowercase();
    let code = if value.contains("windows 拒绝")
        || value.contains("输入线程")
        || value.contains("输入队列")
        || value.contains("输入桌面")
    {
        "RC-207"
    } else if value.contains("普通交互桌面") || value.contains("无法附加交互桌面") {
        "RC-202"
    } else if value.contains("duplicateoutput") || value.contains("gdi->") {
        "VID-105"
    } else if value.contains("h.264") || value.contains("硬编码") {
        if value.contains("首帧") || value.contains("超时") {
            "VID-104"
        } else if value.contains("对端") || value.contains("升级") || value.contains("未启用")
        {
            "VID-101"
        } else if value.contains("解码") || value.contains("呈现") || value.contains("纹理") {
            "VID-103"
        } else {
            "VID-102"
        }
    } else if value.contains("录像") {
        if value.contains("速度") || value.contains("丢帧") || value.contains("队列") {
            "REC-101"
        } else {
            "REC-102"
        }
    } else if value.contains("后台服务")
        || value.contains("初始化")
        || value.contains("windows 服务")
    {
        "SVC-101"
    } else if value.contains("密码强度") || value.contains("新密码至少") {
        "AUTH-102"
    } else if value.contains("账号或密码") || value.contains("邮箱或密码") {
        "AUTH-101"
    } else if value.contains("摄像头") {
        if value.contains("未检测") || value.contains("未选择") {
            "CAM-101"
        } else if value.contains("不支持") || value.contains("升级") {
            "CAM-102"
        } else if value.contains("权限") || value.contains("占用") || value.contains("打开") {
            "CAM-103"
        } else if value.contains("超时") {
            "CAM-104"
        } else if value.contains("格式")
            || value.contains("缓冲")
            || value.contains("分辨率")
            || value.contains("32 mb")
        {
            "CAM-105"
        } else if value.contains("锁定") || value.contains("解锁") {
            "CAM-106"
        } else {
            "CAM-199"
        }
    } else if value.contains("401") || value.contains("expired device credentials") {
        "RC-101"
    } else if value.contains("429") || value.contains("guest capacity") {
        "RC-102"
    } else if value.contains("409") {
        "RC-103"
    } else if value.contains("403") && stage == Stage::Requesting {
        "RC-104"
    } else if value.contains("403") {
        "RC-105"
    } else if value.contains("400") || value.contains("invalid request") {
        "RC-106"
    } else if value.contains("拒绝") || value.contains("rejected") || value.contains("请求已过期")
    {
        "RC-107"
    } else if value.contains("已授权设备响应超时") {
        "RC-109"
    } else if value.contains("等待确认超时") {
        "RC-108"
    } else if value.contains("画面接收超时") {
        "RC-201"
    } else if value.contains("桌面已锁定") || value.contains("桌面不可用") {
        "RC-202"
    } else if value.contains("队列") || value.contains("overrun") {
        "RC-203"
    } else if value.contains("通道已关闭")
        || value.contains("已断开")
        || value.contains("datachannel is not opened")
        || value.contains("datachannel not opened")
        || value.contains("data channel not open")
        || value.contains("data channel is not open")
        || value.contains("association closed")
        || value.contains("broken pipe")
        || value.contains("connection reset")
    {
        "RC-204"
    } else if value.contains("发送拥堵") || value.contains("画面确认超时") {
        "RC-205"
    } else if error
        .downcast_ref::<tokio::task::JoinError>()
        .is_some_and(|error| error.is_panic())
    {
        "RC-206"
    } else if value.contains("cannot reach")
        || value.contains("dns")
        || value.contains("connect error")
        || value.contains("error sending request")
    {
        "RC-301"
    } else if value.contains("timeout") || value.contains("timed out") || value.contains("超时") {
        "RC-302"
    } else if value.contains("500") || value.contains("502") || value.contains("503") {
        "RC-303"
    } else {
        "RC-999"
    };
    let entry = snow_rc::error_codes::lookup(code);
    Diagnostic {
        code: entry.code.as_str(),
        title: entry.title.as_str(),
        reason: entry.reason.as_str(),
        suggestion: entry.suggestion.as_str(),
        stage,
    }
}

#[derive(Clone)]
pub struct Status {
    pub stage: Stage,
    pub diagnostic: Option<Diagnostic>,
    pub stopped_by_user: bool,
}
impl Status {
    pub fn phase(stage: Stage) -> Self {
        Self {
            stage,
            diagnostic: None,
            stopped_by_user: false,
        }
    }
    pub fn failure(error: &anyhow::Error, stage: Stage) -> Self {
        let diagnostic = diagnose(error, stage);
        crate::diagnostics::event(
            "ERROR",
            "connection",
            None,
            diagnostic.code,
            &format!("stage={stage:?} ({}); {error:#}", stage.label()),
        );
        Self {
            stage: Stage::Failed,
            diagnostic: Some(diagnostic),
            stopped_by_user: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    #[test]
    fn classifies_http_and_transport_errors_by_stage() {
        for (message, stage, code) in [
            (
                "403 device or session not authorized",
                Stage::Requesting,
                "RC-104",
            ),
            (
                "403 device or session not authorized",
                Stage::Connected,
                "RC-105",
            ),
            ("409 Conflict", Stage::Requesting, "RC-103"),
            ("429 capacity", Stage::Requesting, "RC-102"),
            ("对方拒绝了请求，或请求已过期", Stage::Approval, "RC-107"),
            ("等待确认超时", Stage::Approval, "RC-108"),
            ("画面接收超时", Stage::Connected, "RC-201"),
            (
                "Windows 拒绝键盘输入，请检查被控端运行权限与输入桌面",
                Stage::Connected,
                "RC-207",
            ),
            ("输入线程已关闭", Stage::Connected, "RC-207"),
            (
                "ICE candidate gathering timed out",
                Stage::Negotiating,
                "RC-302",
            ),
            ("cannot reach Snow_RC server", Stage::Requesting, "RC-301"),
            ("H.264 解码失败", Stage::Connected, "VID-103"),
            ("H.264 硬编码初始化失败：operation=output->DuplicateOutput(gpu)", Stage::Picture, "VID-105"),
            (
                "H.264 采集或编码失败：普通交互桌面已切换",
                Stage::Picture,
                "RC-202",
            ),
            ("摄像头 H.264 首帧确认超时", Stage::Picture, "VID-104"),
            ("对端未提供 H.264 视频轨", Stage::Negotiating, "VID-101"),
            ("录像编码速度不足，已停止录像", Stage::Connected, "REC-101"),
        ] {
            assert_eq!(diagnose(&anyhow!(message), stage).code, code);
        }
    }
}
