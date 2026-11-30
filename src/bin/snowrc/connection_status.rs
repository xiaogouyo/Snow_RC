#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Requesting,
    Approval,
    AuthorizedHost,
    Negotiating,
    Picture,
    Connected,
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
    let (code, title, reason, suggestion) = if value.contains("摄像头") {
        if value.contains("未检测") || value.contains("未选择") {
            (
                "CAM-101",
                "未找到摄像头",
                "共享端未检测到所选摄像头，或设备已被拔出。",
                "让对方重新连接摄像头并刷新设备列表。",
            )
        } else if value.contains("不支持") || value.contains("升级") {
            (
                "CAM-102",
                "摄像头功能需要升级",
                "客户端或协调服务器尚不支持摄像头会话。",
                "两端升级到 v0.0.15 或更新版本后重试。",
            )
        } else if value.contains("权限") || value.contains("占用") || value.contains("打开") {
            (
                "CAM-103",
                "摄像头无法打开",
                "设备可能被其他应用占用，或 Windows 未允许摄像头访问。",
                "让对方关闭占用程序并检查 Windows 摄像头权限，再重新授权。",
            )
        } else if value.contains("超时") {
            (
                "CAM-104",
                "摄像头画面超时",
                "未及时收到摄像头画面，可能是设备响应或带宽不足。",
                "检查摄像头连接和网络；最高画质不会自动降低分辨率。",
            )
        } else if value.contains("格式")
            || value.contains("缓冲")
            || value.contains("分辨率")
            || value.contains("32 mb")
        {
            (
                "CAM-105",
                "摄像头画面格式不可用",
                "当前设备输出模式、尺寸或帧数据无法处理。",
                "重新选择摄像头或重新插拔设备，当前最高支持 8K 原生模式。",
            )
        } else if value.contains("锁定") || value.contains("解锁") {
            (
                "CAM-106",
                "摄像头共享已停止",
                "SnowRC 无法确认共享端处于已解锁的普通桌面，已停止采集。",
                "请在被控端返回普通桌面，再从摄像头按钮重新连接。",
            )
        } else {
            (
                "CAM-199",
                "摄像头连接已中断",
                "摄像头设备或共享通道已停止。",
                "检查对方设备状态，并重新请求摄像头共享。",
            )
        }
    } else if value.contains("401") || value.contains("expired device credentials") {
        (
            "RC-101",
            "设备凭证已失效",
            "服务端未接受当前设备凭证。",
            "请退出后重新登录，免登录模式请重新生成协助信息。",
        )
    } else if value.contains("429") || value.contains("guest capacity") {
        (
            "RC-102",
            "请求过于频繁或服务繁忙",
            "服务端暂时限制了连接请求。",
            "请稍后重试，避免连续点击连接。",
        )
    } else if value.contains("409") {
        (
            "RC-103",
            "设备已有连接任务",
            "连接请求与设备当前会话状态冲突。",
            "请结束两端已有的连接，再重新生成协助信息。",
        )
    } else if value.contains("403") && stage == Stage::Requesting {
        (
            "RC-104",
            "协助信息无效或设备未授权",
            "识别码、验证码可能已过期或被使用，也可能不允许当前设备连接。",
            "请核对识别信息，让对方重新生成；同账号模式确认两端登录同一账号。",
        )
    } else if value.contains("403") {
        (
            "RC-105",
            "会话授权已失效",
            "当前会话已结束、过期，或设备权限已被撤销。",
            "让对方重新发起协助并确认授权。",
        )
    } else if value.contains("400") || value.contains("invalid request") {
        (
            "RC-106",
            "连接信息格式不正确",
            "服务端无法接受本次识别信息。",
            "重新复制完整协助邀请，粘贴后核对识别码与验证码。",
        )
    } else if value.contains("拒绝") || value.contains("rejected") || value.contains("请求已过期")
    {
        (
            "RC-107",
            "请求被拒绝或已过期",
            "服务端未区分拒绝、过期和提前结束，当前请求已不可用。",
            "请联系对方确认，并重新生成协助信息后连接。",
        )
    } else if value.contains("已授权设备响应超时") {
        (
            "RC-109",
            "已授权设备响应超时",
            "被控端未在有效时间内建立连接。",
            "检查对方的无人值守状态。使用摄像头时，请保持被控端窗口打开并解锁。",
        )
    } else if value.contains("等待确认超时") {
        (
            "RC-108",
            "等待对方确认超时",
            "对方尚未在有效时间内接受请求。",
            "请确认被控端正在运行，让对方留意确认提示。",
        )
    } else if value.contains("画面接收超时") {
        (
            "RC-201",
            "未收到远程画面",
            "连接建立后没有收到有效画面，或画面持续中断。",
            "检查对方是否锁屏、停止共享或网络中断；必要时降低画质后重新连接。",
        )
    } else if value.contains("桌面已锁定") || value.contains("桌面不可用") {
        (
            "RC-202",
            "对方桌面暂不可用",
            "共享端可能锁屏、进入安全桌面或无法采集。",
            "请让对方解锁电脑并回到普通桌面，再重新连接。",
        )
    } else if value.contains("队列") || value.contains("overrun") {
        (
            "RC-203",
            "键鼠发送队列拥堵",
            "网络未能及时发送或处理输入，为避免误操作已断开。",
            "检查网络，降低画质后重新连接。",
        )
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
        (
            "RC-204",
            "远程连接已中断",
            "传输通道关闭或链路断开。",
            "检查两端网络和对方程序，再重新连接。",
        )
    } else if value.contains("发送拥堵") || value.contains("画面确认超时") {
        (
            "RC-205",
            "画面发送受阻",
            "发送缓冲区持续拥堵，或等待画面确认超时。",
            "查看直连或中继状态，降低传输分辨率后再试。",
        )
    } else if error
        .downcast_ref::<tokio::task::JoinError>()
        .is_some_and(|error| error.is_panic())
    {
        (
            "RC-206",
            "会话任务意外退出",
            "处理会话的后台任务发生异常。",
            "请记录两端版本、错误编号和当时正在执行的操作。",
        )
    } else if value.contains("cannot reach")
        || value.contains("dns")
        || value.contains("connect error")
        || value.contains("error sending request")
    {
        (
            "RC-301",
            "无法联系协调服务器",
            "网络连接、域名解析或服务暂时不可用。",
            "检查网络与系统代理，稍后重试；确认官方服务可访问。",
        )
    } else if value.contains("timeout") || value.contains("timed out") || value.contains("超时") {
        (
            "RC-302",
            "连接建立超时",
            "协商或传输通道未在规定时间内准备完成。",
            "确认对方在线并已同意，检查两端网络后重试。",
        )
    } else if value.contains("500") || value.contains("502") || value.contains("503") {
        (
            "RC-303",
            "服务器暂时不可用",
            "服务端处理请求失败。",
            "请稍后重试，持续出现时联系管理员。",
        )
    } else {
        (
            "RC-999",
            "连接未能完成",
            "当前阶段发生未分类错误。",
            "根据下方失败阶段检查两端状态，再重新连接；持续出现时反馈错误编号。",
        )
    };
    Diagnostic {
        code,
        title,
        reason,
        suggestion,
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
        Self {
            stage: Stage::Failed,
            diagnostic: Some(diagnose(error, stage)),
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
                "ICE candidate gathering timed out",
                Stage::Negotiating,
                "RC-302",
            ),
            ("cannot reach Snow_RC server", Stage::Requesting, "RC-301"),
        ] {
            assert_eq!(diagnose(&anyhow!(message), stage).code, code);
        }
    }
}
