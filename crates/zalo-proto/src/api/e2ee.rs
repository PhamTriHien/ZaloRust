use std::collections::BTreeMap;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::client::ZaloClient;
use crate::error::{Result, ZaloError};
use crate::models::{
    DeleteMessageTarget, UndoTarget, ZpwServiceMap, de_opt_i32_from_any, de_opt_string_from_any,
    de_string_from_any,
};

const E2EE_DEST_TYPE_USER: i32 = 3;

fn de_opt_i64_from_any<'de, D>(deserializer: D) -> std::result::Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Bool(b)) => Ok(Some(i64::from(b))),
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid i64 number: {n}"))),
        Some(serde_json::Value::String(ref s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if trimmed.eq_ignore_ascii_case("true") {
                Ok(Some(1))
            } else if trimmed.eq_ignore_ascii_case("false") {
                Ok(Some(0))
            } else {
                trimmed
                    .parse::<i64>()
                    .map(Some)
                    .map_err(serde::de::Error::custom)
            }
        }
        Some(other) => Err(serde::de::Error::custom(format!(
            "unexpected value for optional i64: {other}"
        ))),
    }
}

/// Metadata envelope inside an encrypted Zalo E2EE `ext` payload.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct E2eeExtMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i32>,
    #[serde(rename = "e2eeType", default, skip_serializing_if = "Option::is_none")]
    pub e2ee_type: Option<i32>,
    #[serde(rename = "deviceId", default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<i32>,
    #[serde(
        rename = "registrationId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub registration_id: Option<u32>,
    #[serde(rename = "senderId", default, skip_serializing_if = "Option::is_none")]
    pub sender_id: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Receipt item serialized inside `msgInfos.data` for E2EE `delivered` / `seen` acknowledgments.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct E2eeDeliveredItem {
    #[serde(rename = "cmi")]
    pub cli_msg_id: String,
    #[serde(rename = "gmi")]
    pub global_msg_id: String,
    #[serde(rename = "si")]
    pub sender_id: String,
    #[serde(rename = "di")]
    pub dest_id: String,
    #[serde(rename = "mt", default, skip_serializing_if = "Option::is_none")]
    pub msg_type: Option<String>,
    #[serde(rename = "st", default)]
    pub st: i32,
    #[serde(rename = "at", default)]
    pub at: i32,
    #[serde(rename = "cmd", default)]
    pub cmd: i32,
    #[serde(rename = "ts", default)]
    pub ts: i64,
    #[serde(
        rename = "fDI",
        alias = "from_device_id",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_string_from_any"
    )]
    pub from_device_id: Option<String>,
    #[serde(
        rename = "rGmi",
        alias = "real_global_msg_id",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_string_from_any"
    )]
    pub real_global_msg_id: Option<String>,
    #[serde(
        rename = "err",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_i32_from_any"
    )]
    pub err: Option<i32>,
    #[serde(
        rename = "errC",
        alias = "err_c",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_i32_from_any"
    )]
    pub err_c: Option<i32>,
    #[serde(
        rename = "retry",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_i64_from_any"
    )]
    pub retry: Option<i64>,
}

/// Response returned after sending an E2EE message.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct E2eeSendOutcome {
    #[serde(rename = "msgId", default, deserialize_with = "de_string_from_any")]
    pub msg_id: String,
    #[serde(rename = "clientId", default, deserialize_with = "de_string_from_any")]
    pub client_id: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Per-device session entry serialized inside E2EE `init` (`cmd = 543` / `544` / `561`) payloads.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct E2eeInitDeviceEntry {
    #[serde(rename = "deviceId")]
    pub device_id: i32,
    #[serde(
        rename = "registrationId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub registration_id: Option<u32>,
    #[serde(
        rename = "sessionKey",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub session_key: Option<u32>,
    #[serde(rename = "e2eeType", default, skip_serializing_if = "Option::is_none")]
    pub e2ee_type: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

impl ZaloClient {
    /// Sends an E2EE text message (`POST {chat_e2e}/api/e2ee/pc/message/sms`).
    pub async fn send_e2ee_sms(
        &self,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_message_endpoint("/api/e2ee/pc/message/sms", peer_uid, client_id, list_params)
            .await
    }

    /// Sends an E2EE quoted reply (`POST {chat_e2e}/api/e2ee/pc/message/quote`).
    pub async fn send_e2ee_quote(
        &self,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_message_endpoint(
            "/api/e2ee/pc/message/quote",
            peer_uid,
            client_id,
            list_params,
        )
        .await
    }

    /// Sends an E2EE sticker message (`POST {chat_e2e}/api/e2ee/pc/message/sticker`).
    pub async fn send_e2ee_sticker(
        &self,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_message_endpoint(
            "/api/e2ee/pc/message/sticker",
            peer_uid,
            client_id,
            list_params,
        )
        .await
    }

    /// Sends an E2EE link message (`POST {chat_e2e}/api/e2ee/pc/message/link`).
    pub async fn send_e2ee_link(
        &self,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_message_endpoint(
            "/api/e2ee/pc/message/link",
            peer_uid,
            client_id,
            list_params,
        )
        .await
    }

    /// Sends an E2EE photo message (`POST {chat_e2e}/api/e2ee/pc/message/photo`).
    pub async fn send_e2ee_photo(
        &self,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_message_endpoint(
            "/api/e2ee/pc/message/photo",
            peer_uid,
            client_id,
            list_params,
        )
        .await
    }

    /// Sends an E2EE file message (`POST {chat_e2ee}/api/e2ee/pc/message/file`).
    pub async fn send_e2ee_file(
        &self,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_message_endpoint(
            "/api/e2ee/pc/message/file",
            peer_uid,
            client_id,
            list_params,
        )
        .await
    }

    /// Sends an E2EE GIF message (`POST {chat_e2e}/api/e2ee/pc/message/gif`).
    pub async fn send_e2ee_gif(
        &self,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_message_endpoint(
            "/api/e2ee/pc/message/gif",
            peer_uid,
            client_id,
            list_params,
        )
        .await
    }

    /// Sends an E2EE contact card (`POST {chat_e2e}/api/e2ee/pc/message/contact`).
    pub async fn send_e2ee_contact(
        &self,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_message_endpoint(
            "/api/e2ee/pc/message/contact",
            peer_uid,
            client_id,
            list_params,
        )
        .await
    }

    /// Forwards an E2EE message (`POST {chat_e2e}/api/e2ee/pc/message/forward`).
    pub async fn send_e2ee_forward(
        &self,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
        msg_type: Option<&str>,
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_forward_params(peer_uid, client_id, &list_params, msg_type)?;
        self.post_e2ee_endpoint("/api/e2ee/pc/message/forward", &params)
            .await
    }

    /// Recalls a single E2EE message (`POST {chat_e2e}/api/e2ee/pc/message/undo`).
    pub async fn undo_e2ee_message(
        &self,
        peer_uid: &str,
        msg_id: &str,
        cli_msg_id: &str,
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_undo_params(
            peer_uid,
            msg_id,
            cli_msg_id,
            Utc::now().timestamp_millis(),
        )?;
        self.post_e2ee_endpoint("/api/e2ee/pc/message/undo", &params)
            .await
    }

    /// Recalls multiple E2EE messages (`POST {chat_e2e}/api/e2ee/pc/message/multi_undo`).
    pub async fn multi_undo_e2ee_messages(
        &self,
        peer_uid: &str,
        targets: &[UndoTarget],
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_multi_undo_params(peer_uid, targets)?;
        self.post_e2ee_endpoint("/api/e2ee/pc/message/multi_undo", &params)
            .await
    }

    /// Deletes E2EE messages (`POST {chat_e2e}/api/e2ee/pc/message/delete`).
    pub async fn delete_e2ee_messages(
        &self,
        peer_uid: &str,
        targets: &[DeleteMessageTarget],
        only_me: bool,
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_delete_params(
            peer_uid,
            targets,
            only_me,
            Utc::now().timestamp_millis(),
            self.imei(),
        )?;
        self.post_e2ee_endpoint("/api/e2ee/pc/message/delete", &params)
            .await
    }

    /// Deletes an E2EE conversation (`POST {chat_e2e}/api/e2ee/pc/message/deleteconver`).
    pub async fn delete_e2ee_conversation(
        &self,
        peer_uid: &str,
        last_cli_msg_id: &str,
        last_global_msg_id: &str,
        owner_id: &str,
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_delete_conver_params(
            peer_uid,
            last_cli_msg_id,
            last_global_msg_id,
            owner_id,
            Utc::now().timestamp_millis(),
            self.imei(),
        )?;
        self.post_e2ee_endpoint("/api/e2ee/pc/message/deleteconver", &params)
            .await
    }

    /// Sends an E2EE delivery receipt (`POST {chat_e2e}/api/e2ee/pc/t/message/delivered`).
    pub async fn send_e2ee_delivered(
        &self,
        seen: bool,
        items: &[E2eeDeliveredItem],
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_delivered_params(seen, items)?;
        self.post_e2ee_endpoint("/api/e2ee/pc/t/message/delivered", &params)
            .await
    }

    /// Sends an E2EE seen receipt (`POST {chat_e2e}/api/e2ee/pc/t/message/seen`).
    pub async fn send_e2ee_seen(
        &self,
        sender_id: &str,
        items: &[E2eeDeliveredItem],
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_seen_params(sender_id, items, self.imei())?;
        self.post_e2ee_endpoint("/api/e2ee/pc/t/message/seen", &params)
            .await
    }

    /// Fetches IDs of groups with E2EE enabled (`GET {group}/api/group/getlg/e2ee`).
    pub async fn get_e2ee_group_ids(&self) -> Result<Vec<String>> {
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/getlg/e2ee");
        let val = self.get_plain_value(&url_str).await?;
        parse_e2ee_group_ids(val)
    }

    /// Sends an E2EE group text message (`POST {group_e2e}/api/e2ee/pc/group/sms`).
    pub async fn send_e2ee_group_text(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/sms",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            None,
        )
        .await
    }

    /// Sends an E2EE group quoted reply (`POST {group_e2e}/api/e2ee/pc/group/quote`).
    pub async fn send_e2ee_group_quote(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/quote",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            None,
        )
        .await
    }

    /// Sends an E2EE group mention message (`POST {group_e2e}/api/e2ee/pc/group/mention`).
    pub async fn send_e2ee_group_mention(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/mention",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            None,
        )
        .await
    }

    /// Sends an E2EE group sticker message (`POST {group_e2e}/api/e2ee/pc/group/sticker`).
    pub async fn send_e2ee_group_sticker(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/sticker",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            None,
        )
        .await
    }

    /// Sends an E2EE group link message (`POST {group_e2e}/api/e2ee/pc/group/link`).
    pub async fn send_e2ee_group_link(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/link",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            None,
        )
        .await
    }

    /// Sends an E2EE group photo message (`POST {group_e2e}/api/e2ee/pc/group/photo`).
    pub async fn send_e2ee_group_photo(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/photo",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            None,
        )
        .await
    }

    /// Sends an E2EE group file message (`POST {group_e2e}/api/e2ee/pc/group/file`).
    pub async fn send_e2ee_group_file(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/file",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            None,
        )
        .await
    }

    /// Sends an E2EE group GIF message (`POST {group_e2e}/api/e2ee/pc/group/gif`).
    pub async fn send_e2ee_group_gif(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/gif",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            None,
        )
        .await
    }

    /// Sends an E2EE group contact card (`POST {group_e2e}/api/e2ee/pc/group/contact`).
    pub async fn send_e2ee_group_contact(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/contact",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            None,
        )
        .await
    }

    /// Forwards an E2EE group message (`POST {group_e2e}/api/e2ee/pc/group/forward`).
    pub async fn send_e2ee_group_forward(
        &self,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
        msg_type: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.send_e2ee_group_message_endpoint(
            "/api/e2ee/pc/group/forward",
            group_id,
            client_id,
            msg_payload,
            e2ee_ext,
            msg_type,
        )
        .await
    }

    /// Recalls a single E2EE group message (`POST {group_e2e}/api/e2ee/pc/group/undoMsg`).
    pub async fn undo_e2ee_group_message(
        &self,
        group_id: &str,
        msg_id: &str,
        cli_msg_id: &str,
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_group_undo_params(
            group_id,
            msg_id,
            cli_msg_id,
            Utc::now().timestamp_millis(),
            self.imei(),
        )?;
        self.post_e2ee_group_endpoint("/api/e2ee/pc/group/undoMsg", &params)
            .await
    }

    /// Recalls multiple E2EE group messages (`POST {group_e2e}/api/e2ee/pc/group/multiUndoMsg`).
    pub async fn multi_undo_e2ee_group_messages(
        &self,
        group_id: &str,
        targets: &[UndoTarget],
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_group_multi_undo_params(group_id, targets)?;
        self.post_e2ee_group_endpoint("/api/e2ee/pc/group/multiUndoMsg", &params)
            .await
    }

    /// Deletes E2EE group messages (`POST {group_e2e}/api/e2ee/pc/group/deleteMsg`).
    pub async fn delete_e2ee_group_message(
        &self,
        group_id: &str,
        targets: &[DeleteMessageTarget],
        only_me: bool,
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_group_delete_params(
            group_id,
            targets,
            only_me,
            Utc::now().timestamp_millis(),
        )?;
        self.post_e2ee_group_endpoint("/api/e2ee/pc/group/deleteMsg", &params)
            .await
    }

    /// Deletes an E2EE group conversation (`POST {group_e2e}/api/e2ee/pc/group/deleteConv`).
    pub async fn delete_e2ee_group_conversation(
        &self,
        group_id: &str,
        last_cli_msg_id: &str,
        last_global_msg_id: &str,
        owner_id: &str,
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_group_delete_conver_params(
            group_id,
            last_cli_msg_id,
            last_global_msg_id,
            owner_id,
            Utc::now().timestamp_millis(),
            self.imei(),
        )?;
        self.post_e2ee_group_endpoint("/api/e2ee/pc/group/deleteConv", &params)
            .await
    }

    /// Sends an E2EE group delivery receipt (`POST {group_e2e}/api/e2ee/pc/t/group/delivered`).
    pub async fn send_e2ee_group_delivered(
        &self,
        items: &[serde_json::Value],
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_group_delivered_params(items)?;
        self.post_e2ee_group_endpoint("/api/e2ee/pc/t/group/delivered", &params)
            .await
    }

    /// Sends an E2EE group seen receipt (`POST {group_e2e}/api/e2ee/pc/t/group/seen`).
    pub async fn send_e2ee_group_seen(
        &self,
        items: &[serde_json::Value],
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_group_seen_params(items, self.imei())?;
        self.post_e2ee_group_endpoint("/api/e2ee/pc/t/group/seen", &params)
            .await
    }

    async fn send_e2ee_message_endpoint(
        &self,
        path: &str,
        peer_uid: &str,
        client_id: i64,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_send_params(peer_uid, client_id, &list_params)?;
        self.post_e2ee_endpoint(path, &params).await
    }

    async fn send_e2ee_group_message_endpoint(
        &self,
        path: &str,
        group_id: &str,
        client_id: i64,
        msg_payload: serde_json::Value,
        e2ee_ext: Option<serde_json::Value>,
        forward_msg_type: Option<&str>,
    ) -> Result<serde_json::Value> {
        let params = build_e2ee_group_send_params(
            group_id,
            msg_payload,
            client_id,
            e2ee_ext,
            forward_msg_type,
        )?;
        self.post_e2ee_group_endpoint(path, &params).await
    }

    async fn post_e2ee_endpoint(
        &self,
        path: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let base = ZpwServiceMap::pick(&self.service_map().chat_e2e, "chat_e2e")?;
        let url_str = format!("{}{path}", base.trim_end_matches('/'));
        self.post_encrypted_value(&url_str, params, &[]).await
    }

    async fn post_e2ee_group_endpoint(
        &self,
        path: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().group_e2e, "group_e2e")?;
        let url_str = format!("{}{path}", base.trim_end_matches('/'));
        self.post_encrypted_value(&url_str, params, &[]).await
    }
}

/// Builds the encrypted request payload for `/api/e2ee/pc/message/*` send endpoints.
pub fn build_e2ee_send_params(
    peer_uid: &str,
    client_id: i64,
    list_params: &[serde_json::Value],
) -> Result<serde_json::Value> {
    let tid = peer_uid.trim();
    if tid.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing peer_uid for E2EE send".into(),
        ));
    }
    if list_params.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing list_params for E2EE send".into(),
        ));
    }
    Ok(serde_json::json!({
        "listParams": serde_json::to_string(list_params)?,
        "destType": E2EE_DEST_TYPE_USER,
        "threadId": tid,
        "clientId": client_id,
    }))
}

/// Builds the encrypted request payload for `/api/e2ee/pc/message/forward`.
pub fn build_e2ee_forward_params(
    peer_uid: &str,
    client_id: i64,
    list_params: &[serde_json::Value],
    msg_type: Option<&str>,
) -> Result<serde_json::Value> {
    let mut params = build_e2ee_send_params(peer_uid, client_id, list_params)?;
    if let Some(mt) = msg_type.map(str::trim).filter(|s| !s.is_empty())
        && let Some(obj) = params.as_object_mut()
    {
        obj.insert("msgType".into(), serde_json::json!(mt));
    }
    Ok(params)
}

fn build_e2ee_undo_params(
    peer_uid: &str,
    msg_id: &str,
    cli_msg_id: &str,
    client_id: i64,
) -> Result<serde_json::Value> {
    let tid = peer_uid.trim();
    if tid.is_empty() || msg_id.trim().is_empty() || cli_msg_id.trim().is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing peer_uid, msg_id, or cli_msg_id for undo_e2ee_message".into(),
        ));
    }
    Ok(serde_json::json!({
        "toid": tid,
        "msgId": msg_id,
        "clientId": client_id,
        "cliMsgIdUndo": cli_msg_id,
        "destType": E2EE_DEST_TYPE_USER,
    }))
}

fn build_e2ee_multi_undo_params(
    peer_uid: &str,
    targets: &[UndoTarget],
) -> Result<serde_json::Value> {
    let tid = peer_uid.trim();
    if tid.is_empty() || targets.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing peer_uid or targets for multi_undo_e2ee_messages".into(),
        ));
    }
    Ok(serde_json::json!({
        "toid": tid,
        "msgs": targets,
        "destType": E2EE_DEST_TYPE_USER,
    }))
}

fn build_e2ee_delete_params(
    peer_uid: &str,
    targets: &[DeleteMessageTarget],
    only_me: bool,
    cli_msg_id: i64,
    imei: &str,
) -> Result<serde_json::Value> {
    let tid = peer_uid.trim();
    if tid.is_empty() || targets.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing peer_uid or targets for delete_e2ee_messages".into(),
        ));
    }
    let msgs: Vec<serde_json::Value> = targets
        .iter()
        .map(|target| {
            let dest_id = if target.thread_id.trim().is_empty() {
                tid
            } else {
                target.thread_id.trim()
            };
            serde_json::json!({
                "cliMsgId": target.cli_msg_id,
                "globalMsgId": target.msg_id,
                "ownerId": target.uid_from,
                "destId": dest_id,
            })
        })
        .collect();
    Ok(serde_json::json!({
        "toid": tid,
        "cliMsgId": cli_msg_id,
        "msgs": msgs,
        "onlyMe": if only_me { 1 } else { 0 },
        "imei": imei,
        "destType": E2EE_DEST_TYPE_USER,
    }))
}

fn build_e2ee_delete_conver_params(
    peer_uid: &str,
    last_cli_msg_id: &str,
    last_global_msg_id: &str,
    owner_id: &str,
    cli_msg_id: i64,
    imei: &str,
) -> Result<serde_json::Value> {
    let tid = peer_uid.trim();
    if tid.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing peer_uid for delete_e2ee_conversation".into(),
        ));
    }
    Ok(serde_json::json!({
        "toid": tid,
        "cliMsgId": cli_msg_id,
        "conver": {
            "ownerId": owner_id,
            "cliMsgId": last_cli_msg_id,
            "globalMsgId": last_global_msg_id,
        },
        "onlyMe": 1,
        "imei": imei,
        "destType": E2EE_DEST_TYPE_USER,
    }))
}

/// Builds the encrypted request payload for `/api/e2ee/pc/t/message/delivered`.
pub fn build_e2ee_delivered_params(
    seen: bool,
    items: &[E2eeDeliveredItem],
) -> Result<serde_json::Value> {
    if items.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "items cannot be empty for send_e2ee_delivered".into(),
        ));
    }
    let msg_infos = serde_json::json!({
        "seen": if seen { 1 } else { 0 },
        "data": items,
    })
    .to_string();
    Ok(serde_json::json!({
        "msgInfos": msg_infos,
    }))
}

/// Builds the encrypted request payload for `/api/e2ee/pc/t/message/seen`.
pub fn build_e2ee_seen_params(
    sender_id: &str,
    items: &[E2eeDeliveredItem],
    imei: &str,
) -> Result<serde_json::Value> {
    let sid = sender_id.trim();
    if sid.is_empty() || items.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing sender_id or items for send_e2ee_seen".into(),
        ));
    }
    let msg_infos = serde_json::json!({
        "data": items,
        "senderId": sid,
    })
    .to_string();
    Ok(serde_json::json!({
        "msgInfos": msg_infos,
        "imei": imei,
    }))
}

fn clean_group_id(group_id: &str) -> Result<&str> {
    let trimmed = group_id.trim();
    let grid = trimmed.strip_prefix('g').unwrap_or(trimmed).trim();
    if grid.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing group_id for E2EE group request".into(),
        ));
    }
    Ok(grid)
}

/// Builds the flat encrypted request payload for `/api/e2ee/pc/group/*` send endpoints.
pub fn build_e2ee_group_send_params(
    group_id: &str,
    msg_payload: serde_json::Value,
    client_id: i64,
    e2ee_ext: Option<serde_json::Value>,
    forward_msg_type: Option<&str>,
) -> Result<serde_json::Value> {
    let grid = clean_group_id(group_id)?;
    let serde_json::Value::Object(mut map) = msg_payload else {
        return Err(ZaloError::InvalidArgument(
            "msg_payload must be a JSON object for E2EE group send".into(),
        ));
    };
    map.insert("grid".into(), serde_json::json!(grid));
    map.insert("clientId".into(), serde_json::json!(client_id));
    if let Some(ext) = e2ee_ext.filter(|v| !v.is_null()) {
        map.insert("e2eeExt".into(), ext);
    }
    if let Some(mt) = forward_msg_type.map(str::trim).filter(|s| !s.is_empty()) {
        map.insert("msgType".into(), serde_json::json!(mt));
    }
    Ok(serde_json::Value::Object(map))
}

fn build_e2ee_group_undo_params(
    group_id: &str,
    msg_id: &str,
    cli_msg_id: &str,
    client_id: i64,
    imei: &str,
) -> Result<serde_json::Value> {
    let grid = clean_group_id(group_id)?;
    if msg_id.trim().is_empty() || cli_msg_id.trim().is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing msg_id or cli_msg_id for undo_e2ee_group_message".into(),
        ));
    }
    Ok(serde_json::json!({
        "msgId": msg_id,
        "grid": grid,
        "clientId": client_id,
        "visibility": 0,
        "cliMsgIdUndo": cli_msg_id,
        "imei": imei,
    }))
}

fn build_e2ee_group_multi_undo_params(
    group_id: &str,
    targets: &[UndoTarget],
) -> Result<serde_json::Value> {
    let grid = clean_group_id(group_id)?;
    if targets.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing targets for multi_undo_e2ee_group_messages".into(),
        ));
    }
    Ok(serde_json::json!({
        "grid": grid,
        "msgs": targets,
    }))
}

fn build_e2ee_group_delete_params(
    group_id: &str,
    targets: &[DeleteMessageTarget],
    only_me: bool,
    cli_msg_id: i64,
) -> Result<serde_json::Value> {
    let grid = clean_group_id(group_id)?;
    if targets.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing targets for delete_e2ee_group_message".into(),
        ));
    }
    let msgs: Vec<serde_json::Value> = targets
        .iter()
        .map(|target| {
            let trimmed_tid = target.thread_id.trim();
            let dest_id = if trimmed_tid.is_empty() {
                grid
            } else {
                trimmed_tid.strip_prefix('g').unwrap_or(trimmed_tid).trim()
            };
            serde_json::json!({
                "cliMsgId": target.cli_msg_id,
                "globalMsgId": target.msg_id,
                "ownerId": target.uid_from,
                "destId": dest_id,
            })
        })
        .collect();
    Ok(serde_json::json!({
        "grid": grid,
        "cliMsgId": cli_msg_id,
        "msgs": msgs,
        "onlyMe": if only_me { 1 } else { 0 },
    }))
}

fn build_e2ee_group_delete_conver_params(
    group_id: &str,
    last_cli_msg_id: &str,
    last_global_msg_id: &str,
    owner_id: &str,
    cli_msg_id: i64,
    imei: &str,
) -> Result<serde_json::Value> {
    let grid = clean_group_id(group_id)?;
    Ok(serde_json::json!({
        "grid": grid,
        "cliMsgId": cli_msg_id,
        "conver": {
            "ownerId": owner_id,
            "cliMsgId": last_cli_msg_id,
            "globalMsgId": last_global_msg_id,
        },
        "onlyMe": 1,
        "imei": imei,
    }))
}

/// Builds the encrypted request payload for `/api/e2ee/pc/t/group/delivered`.
pub fn build_e2ee_group_delivered_params(
    items: &[serde_json::Value],
) -> Result<serde_json::Value> {
    if items.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "items cannot be empty for send_e2ee_group_delivered".into(),
        ));
    }
    Ok(serde_json::json!({
        "msgInfos": serde_json::to_string(items)?,
    }))
}

/// Builds the encrypted request payload for `/api/e2ee/pc/t/group/seen`.
pub fn build_e2ee_group_seen_params(
    items: &[serde_json::Value],
    imei: &str,
) -> Result<serde_json::Value> {
    if items.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "items cannot be empty for send_e2ee_group_seen".into(),
        ));
    }
    Ok(serde_json::json!({
        "msgInfos": serde_json::to_string(items)?,
        "imei": imei,
    }))
}

fn parse_e2ee_group_ids(val: serde_json::Value) -> Result<Vec<String>> {
    let normalized = match val {
        serde_json::Value::String(ref s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(Vec::new());
            }
            serde_json::from_str::<serde_json::Value>(trimmed)?
        }
        other => other,
    };

    match normalized {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::Array(arr) => Ok(extract_id_array(&arr)),
        serde_json::Value::Object(map) => {
            for key in ["gridVerMap", "gids", "ids", "groups", "data"] {
                if let Some(sub) = map.get(key) {
                    match sub {
                        serde_json::Value::Array(arr) => return Ok(extract_id_array(arr)),
                        serde_json::Value::Object(inner) => {
                            return Ok(inner.keys().cloned().collect());
                        }
                        _ => {}
                    }
                }
            }
            Ok(map.keys().cloned().collect())
        }
        _ => Ok(Vec::new()),
    }
}

fn extract_id_array(arr: &[serde_json::Value]) -> Vec<String> {
    arr.iter()
        .filter_map(|v| match v {
            serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::ZaloSession;
    use crate::crypto;
    use crate::models::{LoginInfo, ServerInfo, ThreadType};
    use crate::version::ApiVersionInfo;
    use base64::Engine as _;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    fn test_client_with_base(chat_e2e_base: &str, group_base: &str) -> ZaloClient {
        let secret_key = base64::engine::general_purpose::STANDARD.encode([9u8; 16]);
        let login_info = LoginInfo {
            zpw_service_map_v3: ZpwServiceMap {
                chat_e2e: vec![chat_e2e_base.to_string()],
                group: vec![group_base.to_string()],
                ..Default::default()
            },
            ..Default::default()
        };
        let session = ZaloSession {
            uid: "111111".into(),
            imei: "imei-e2ee-test".into(),
            secret_key,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info,
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        ZaloClient::from_session(session).unwrap()
    }

    #[test]
    fn builder_helpers_produce_expected_payloads() {
        let lp = vec![serde_json::json!({
            "deviceId": "dev-1",
            "e2eeType": 1,
            "content": "base64payload"
        })];
        let send = build_e2ee_send_params("222222", 1_700_000_000_001, &lp).unwrap();
        assert_eq!(send["destType"], E2EE_DEST_TYPE_USER);
        assert_eq!(send["threadId"], "222222");
        assert_eq!(send["clientId"], 1_700_000_000_001i64);
        assert!(send["clientId"].is_i64());
        let parsed_lp: Vec<serde_json::Value> =
            serde_json::from_str(send["listParams"].as_str().unwrap()).unwrap();
        assert_eq!(parsed_lp, lp);

        let fwd_with_type =
            build_e2ee_forward_params("222222", 1_700_000_000_002, &lp, Some("webchat")).unwrap();
        assert_eq!(fwd_with_type["clientId"], 1_700_000_000_002i64);
        assert_eq!(fwd_with_type["msgType"], "webchat");
        let fwd_no_type =
            build_e2ee_forward_params("222222", 1_700_000_000_003, &lp, None).unwrap();
        assert!(fwd_no_type.get("msgType").is_none());

        assert!(build_e2ee_send_params("", 1, &lp).is_err());
        assert!(build_e2ee_send_params("222222", 1, &[]).is_err());

        let item = E2eeDeliveredItem {
            cli_msg_id: "101".into(),
            global_msg_id: "9001".into(),
            sender_id: "222222".into(),
            dest_id: "111111".into(),
            msg_type: Some("chat.e2ee".into()),
            st: 0,
            at: 0,
            cmd: 0,
            ts: 1_700_000_000_002,
            from_device_id: Some("2".into()),
            real_global_msg_id: Some("rgmi-9001".into()),
            err: Some(-1),
            err_c: Some(-1),
            retry: Some(1),
        };
        let deliv = build_e2ee_delivered_params(true, std::slice::from_ref(&item)).unwrap();
        let deliv_info: serde_json::Value =
            serde_json::from_str(deliv["msgInfos"].as_str().unwrap()).unwrap();
        assert_eq!(deliv_info["seen"], 1);
        assert_eq!(deliv_info["data"][0]["cmi"], "101");
        assert_eq!(deliv_info["data"][0]["gmi"], "9001");
        assert_eq!(deliv_info["data"][0]["fDI"], "2");
        assert_eq!(deliv_info["data"][0]["rGmi"], "rgmi-9001");
        assert_eq!(deliv_info["data"][0]["err"], -1);
        assert_eq!(deliv_info["data"][0]["errC"], -1);
        assert_eq!(deliv_info["data"][0]["retry"], 1);

        let seen = build_e2ee_seen_params("222222", &[item], "imei-1").unwrap();
        assert_eq!(seen["imei"], "imei-1");
        let seen_info: serde_json::Value =
            serde_json::from_str(seen["msgInfos"].as_str().unwrap()).unwrap();
        assert_eq!(seen_info["senderId"], "222222");
        assert_eq!(seen_info["data"][0]["fDI"], "2");
        assert_eq!(seen_info["data"][0]["rGmi"], "rgmi-9001");

        let undo = build_e2ee_undo_params("222222", "9001", "101", 55).unwrap();
        assert_eq!(undo["toid"], "222222");
        assert_eq!(undo["msgId"], "9001");
        assert_eq!(undo["cliMsgIdUndo"], "101");
        assert_eq!(undo["destType"], 3);

        let multi_undo = build_e2ee_multi_undo_params(
            "222222",
            &[UndoTarget {
                cli_msg_id: "102".into(),
                cli_msg_id_undo: "101".into(),
                global_msg_id: "9001".into(),
            }],
        )
        .unwrap();
        assert_eq!(multi_undo["toid"], "222222");
        assert_eq!(multi_undo["destType"], 3);

        let del = build_e2ee_delete_params(
            "222222",
            &[DeleteMessageTarget {
                cli_msg_id: "101".into(),
                msg_id: "9001".into(),
                uid_from: "222222".into(),
                thread_id: "222222".into(),
                thread_type: ThreadType::User,
            }],
            true,
            77,
            "imei-1",
        )
        .unwrap();
        assert_eq!(del["onlyMe"], 1);
        assert_eq!(del["msgs"][0]["globalMsgId"], "9001");
        assert_eq!(del["destType"], 3);

        let del_conver = build_e2ee_delete_conver_params(
            "222222",
            "101",
            "9001",
            "222222",
            88,
            "imei-conver",
        )
        .unwrap();
        assert_eq!(del_conver["toid"], "222222");
        assert_eq!(del_conver["cliMsgId"], 88);
        assert_eq!(del_conver["onlyMe"], 1);
        assert_eq!(del_conver["imei"], "imei-conver");
        assert_eq!(del_conver["destType"], 3);
        assert_eq!(del_conver["conver"]["globalMsgId"], "9001");
    }

    #[test]
    fn e2ee_delivered_item_deserializes_wire_and_alias_fields() {
        let from_wire: E2eeDeliveredItem = serde_json::from_value(serde_json::json!({
            "cmi": "10",
            "gmi": "20",
            "si": "30",
            "di": "40",
            "fDI": 2,
            "rGmi": "rg-20",
            "err": -1,
            "errC": -2,
            "retry": true
        }))
        .unwrap();
        assert_eq!(from_wire.from_device_id.as_deref(), Some("2"));
        assert_eq!(from_wire.real_global_msg_id.as_deref(), Some("rg-20"));
        assert_eq!(from_wire.err, Some(-1));
        assert_eq!(from_wire.err_c, Some(-2));
        assert_eq!(from_wire.retry, Some(1));

        let from_alias: E2eeDeliveredItem = serde_json::from_value(serde_json::json!({
            "cmi": "11",
            "gmi": "21",
            "si": "31",
            "di": "41",
            "from_device_id": "dev-pc",
            "real_global_msg_id": "rg-21",
            "err_c": 0,
            "retry": 3
        }))
        .unwrap();
        assert_eq!(from_alias.from_device_id.as_deref(), Some("dev-pc"));
        assert_eq!(from_alias.real_global_msg_id.as_deref(), Some("rg-21"));
        assert_eq!(from_alias.err, None);
        assert_eq!(from_alias.err_c, Some(0));
        assert_eq!(from_alias.retry, Some(3));
    }

    #[test]
    fn parse_e2ee_group_ids_handles_variants() {
        assert_eq!(
            parse_e2ee_group_ids(serde_json::json!({"gridVerMap": {"g1": 1, "g2": 2}})).unwrap(),
            vec!["g1".to_string(), "g2".to_string()]
        );
        assert_eq!(
            parse_e2ee_group_ids(serde_json::json!(r#"["100", 200]"#)).unwrap(),
            vec!["100".to_string(), "200".to_string()]
        );
    }

    #[tokio::test]
    async fn send_e2ee_sms_and_get_group_ids_over_mock_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let client = test_client_with_base(&base_url, &base_url);
        let sk = client.secret_key().to_string();

        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req_str.lines().next().unwrap_or("");
                let data_json = if first_line.starts_with("POST /api/e2ee/pc/message/sms") {
                    let body = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                    let params_val = url::form_urlencoded::parse(body.as_bytes())
                        .find(|(k, _)| k == "params")
                        .map(|(_, v)| v.into_owned())
                        .unwrap();
                    let decoded = crypto::decode_aes(&sk, &params_val).unwrap();
                    let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
                    assert_eq!(parsed["destType"], 3);
                    assert_eq!(parsed["threadId"], "222222");
                    assert_eq!(parsed["clientId"], 42);
                    serde_json::json!({ "msgId": "888001" })
                } else if first_line.starts_with("GET /api/group/getlg/e2ee") {
                    serde_json::json!({ "gids": ["5001", "5002"] })
                } else {
                    panic!("unexpected request: {first_line}");
                };

                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful",
                    "data": data_json
                });
                let enc = crypto::encode_aes(&sk, &inner.to_string()).unwrap();
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful",
                    "data": enc
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    outer.len(),
                    outer
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let send_res = client
            .send_e2ee_sms(
                "222222",
                42,
                vec![serde_json::json!({"deviceId": "pc", "content": "abc"})],
            )
            .await
            .unwrap();
        assert_eq!(send_res["msgId"], "888001");

        let gids = client.get_e2ee_group_ids().await.unwrap();
        assert_eq!(gids, vec!["5001".to_string(), "5002".to_string()]);
        srv.await.unwrap();
    }

    fn test_client_with_group_e2e_base(group_e2e_base: &str) -> ZaloClient {
        let secret_key = base64::engine::general_purpose::STANDARD.encode([9u8; 16]);
        let login_info = LoginInfo {
            zpw_service_map_v3: ZpwServiceMap {
                group_e2e: vec![group_e2e_base.to_string()],
                ..Default::default()
            },
            ..Default::default()
        };
        let session = ZaloSession {
            uid: "111111".into(),
            imei: "imei-group-e2ee-test".into(),
            secret_key,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info,
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        ZaloClient::from_session(session).unwrap()
    }

    #[test]
    fn group_builder_helpers_produce_flat_payloads() {
        let send = build_e2ee_group_send_params(
            "g90001",
            serde_json::json!({
                "message": "cipher-b64",
                "e2eeType": 1,
                "sKeyId": 7
            }),
            1_700_000_000_123,
            Some(serde_json::json!({ "version": 1, "senderId": "111111" })),
            None,
        )
        .unwrap();
        assert_eq!(send["grid"], "90001");
        assert_eq!(send["clientId"], 1_700_000_000_123i64);
        assert_eq!(send["message"], "cipher-b64");
        assert_eq!(send["e2eeType"], 1);
        assert_eq!(send["sKeyId"], 7);
        assert_eq!(send["e2eeExt"]["version"], 1);
        assert!(send.get("listParams").is_none());
        assert!(send.get("msgType").is_none());

        let fwd = build_e2ee_group_send_params(
            "90001",
            serde_json::json!({ "message": "fwd-b64" }),
            55,
            None,
            Some("webchat"),
        )
        .unwrap();
        assert_eq!(fwd["grid"], "90001");
        assert_eq!(fwd["clientId"], 55);
        assert_eq!(fwd["msgType"], "webchat");
        assert!(fwd.get("e2eeExt").is_none());

        assert!(build_e2ee_group_send_params("g", serde_json::json!({}), 1, None, None).is_err());
        assert!(build_e2ee_group_send_params("90001", serde_json::json!([]), 1, None, None).is_err());

        let undo = build_e2ee_group_undo_params("g90001", "8001", "7001", 99, "imei-g").unwrap();
        assert_eq!(undo["msgId"], "8001");
        assert_eq!(undo["grid"], "90001");
        assert_eq!(undo["clientId"], 99);
        assert_eq!(undo["visibility"], 0);
        assert_eq!(undo["cliMsgIdUndo"], "7001");
        assert_eq!(undo["imei"], "imei-g");

        let multi_undo = build_e2ee_group_multi_undo_params(
            "g90001",
            &[UndoTarget {
                cli_msg_id: "7002".into(),
                cli_msg_id_undo: "7001".into(),
                global_msg_id: "8001".into(),
            }],
        )
        .unwrap();
        assert_eq!(multi_undo["grid"], "90001");
        assert_eq!(multi_undo["msgs"][0]["globalMsgId"], "8001");

        let del = build_e2ee_group_delete_params(
            "g90001",
            &[DeleteMessageTarget {
                cli_msg_id: "7001".into(),
                msg_id: "8001".into(),
                uid_from: "222222".into(),
                thread_id: "g90001".into(),
                thread_type: ThreadType::Group,
            }],
            false,
            77,
        )
        .unwrap();
        assert_eq!(del["grid"], "90001");
        assert_eq!(del["cliMsgId"], 77);
        assert_eq!(del["onlyMe"], 0);
        assert_eq!(del["msgs"][0]["destId"], "90001");
        assert_eq!(del["msgs"][0]["globalMsgId"], "8001");

        let del_conv = build_e2ee_group_delete_conver_params(
            "g90001",
            "7001",
            "8001",
            "222222",
            88,
            "imei-conv",
        )
        .unwrap();
        assert_eq!(del_conv["grid"], "90001");
        assert_eq!(del_conv["cliMsgId"], 88);
        assert_eq!(del_conv["onlyMe"], 1);
        assert_eq!(del_conv["imei"], "imei-conv");
        assert_eq!(del_conv["conver"]["ownerId"], "222222");
        assert_eq!(del_conv["conver"]["globalMsgId"], "8001");

        let items = vec![serde_json::json!({
            "cmi": "101",
            "gmi": "9001",
            "si": "222222",
            "di": "90001"
        })];
        let deliv = build_e2ee_group_delivered_params(&items).unwrap();
        let deliv_parsed: Vec<serde_json::Value> =
            serde_json::from_str(deliv["msgInfos"].as_str().unwrap()).unwrap();
        assert_eq!(deliv_parsed, items);

        let seen = build_e2ee_group_seen_params(&items, "imei-seen").unwrap();
        assert_eq!(seen["imei"], "imei-seen");
        let seen_parsed: Vec<serde_json::Value> =
            serde_json::from_str(seen["msgInfos"].as_str().unwrap()).unwrap();
        assert_eq!(seen_parsed, items);
    }

    #[tokio::test]
    async fn group_e2ee_endpoints_route_to_group_e2e_service_and_encrypt_flat_params() {
        let chat_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chat_addr = chat_listener.local_addr().unwrap();
        let group_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let group_addr = group_listener.local_addr().unwrap();

        let secret_key = base64::engine::general_purpose::STANDARD.encode([9u8; 16]);
        let login_info = LoginInfo {
            zpw_service_map_v3: ZpwServiceMap {
                chat_e2e: vec![format!("http://{chat_addr}")],
                group_e2e: vec![format!("http://{group_addr}")],
                ..Default::default()
            },
            ..Default::default()
        };
        let client = ZaloClient::from_session(ZaloSession {
            uid: "111111".into(),
            imei: "imei-group-e2ee-test".into(),
            secret_key: secret_key.clone(),
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info,
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        })
        .unwrap();

        let expected_paths = [
            "/api/e2ee/pc/group/sms",
            "/api/e2ee/pc/group/quote",
            "/api/e2ee/pc/group/mention",
            "/api/e2ee/pc/group/sticker",
            "/api/e2ee/pc/group/link",
            "/api/e2ee/pc/group/photo",
            "/api/e2ee/pc/group/file",
            "/api/e2ee/pc/group/gif",
            "/api/e2ee/pc/group/contact",
            "/api/e2ee/pc/group/forward",
            "/api/e2ee/pc/group/undoMsg",
            "/api/e2ee/pc/group/multiUndoMsg",
            "/api/e2ee/pc/group/deleteMsg",
            "/api/e2ee/pc/group/deleteConv",
            "/api/e2ee/pc/t/group/delivered",
            "/api/e2ee/pc/t/group/seen",
        ];

        let sk = secret_key;
        let srv = tokio::spawn(async move {
            let mut seen_paths = Vec::new();
            for _ in 0..expected_paths.len() {
                let (mut sock, _) = group_listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req_str.lines().next().unwrap_or("");
                let path_part = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .to_string();
                let body = req_str.split("\r\n\r\n").nth(1).unwrap_or("");
                let params_val = url::form_urlencoded::parse(body.as_bytes())
                    .find(|(k, _)| k == "params")
                    .map(|(_, v)| v.into_owned())
                    .unwrap();
                let decoded = crypto::decode_aes(&sk, &params_val).unwrap();
                let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();

                match path_part.as_str() {
                    "/api/e2ee/pc/group/forward" => {
                        assert_eq!(parsed["grid"], "5001");
                        assert_eq!(parsed["msgType"], "chat.video.msg");
                        assert!(parsed.get("listParams").is_none());
                    }
                    "/api/e2ee/pc/group/undoMsg" => {
                        assert_eq!(parsed["grid"], "5001");
                        assert_eq!(parsed["msgId"], "901");
                        assert_eq!(parsed["visibility"], 0);
                        assert_eq!(parsed["cliMsgIdUndo"], "101");
                        assert_eq!(parsed["imei"], "imei-group-e2ee-test");
                    }
                    "/api/e2ee/pc/group/multiUndoMsg" => {
                        assert_eq!(parsed["grid"], "5001");
                        assert_eq!(parsed["msgs"][0]["globalMsgId"], "901");
                    }
                    "/api/e2ee/pc/group/deleteMsg" => {
                        assert_eq!(parsed["grid"], "5001");
                        assert_eq!(parsed["onlyMe"], 1);
                    }
                    "/api/e2ee/pc/group/deleteConv" => {
                        assert_eq!(parsed["grid"], "5001");
                        assert_eq!(parsed["onlyMe"], 1);
                        assert_eq!(parsed["imei"], "imei-group-e2ee-test");
                    }
                    "/api/e2ee/pc/t/group/delivered" => {
                        let arr: Vec<serde_json::Value> =
                            serde_json::from_str(parsed["msgInfos"].as_str().unwrap()).unwrap();
                        assert_eq!(arr[0]["gmi"], "901");
                    }
                    "/api/e2ee/pc/t/group/seen" => {
                        assert_eq!(parsed["imei"], "imei-group-e2ee-test");
                        let arr: Vec<serde_json::Value> =
                            serde_json::from_str(parsed["msgInfos"].as_str().unwrap()).unwrap();
                        assert_eq!(arr[0]["gmi"], "901");
                    }
                    _ => {
                        assert_eq!(parsed["grid"], "5001");
                        assert_eq!(parsed["clientId"], 100);
                        assert!(parsed.get("listParams").is_none());
                    }
                }

                seen_paths.push(path_part.clone());
                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful",
                    "data": { "path": path_part }
                });
                let enc = crypto::encode_aes(&sk, &inner.to_string()).unwrap();
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful",
                    "data": enc
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    outer.len(),
                    outer
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            seen_paths
        });

        let payload = serde_json::json!({ "message": "enc", "e2eeType": 1 });
        let ext = Some(serde_json::json!({ "version": 1 }));
        assert_eq!(
            client.send_e2ee_group_text("g5001", 100, payload.clone(), ext.clone()).await.unwrap()["path"],
            "/api/e2ee/pc/group/sms"
        );
        assert_eq!(
            client.send_e2ee_group_quote("g5001", 100, payload.clone(), ext.clone()).await.unwrap()["path"],
            "/api/e2ee/pc/group/quote"
        );
        assert_eq!(
            client.send_e2ee_group_mention("g5001", 100, payload.clone(), ext.clone()).await.unwrap()["path"],
            "/api/e2ee/pc/group/mention"
        );
        assert_eq!(
            client.send_e2ee_group_sticker("g5001", 100, payload.clone(), ext.clone()).await.unwrap()["path"],
            "/api/e2ee/pc/group/sticker"
        );
        assert_eq!(
            client.send_e2ee_group_link("g5001", 100, payload.clone(), ext.clone()).await.unwrap()["path"],
            "/api/e2ee/pc/group/link"
        );
        assert_eq!(
            client.send_e2ee_group_photo("g5001", 100, payload.clone(), ext.clone()).await.unwrap()["path"],
            "/api/e2ee/pc/group/photo"
        );
        assert_eq!(
            client.send_e2ee_group_file("g5001", 100, payload.clone(), ext.clone()).await.unwrap()["path"],
            "/api/e2ee/pc/group/file"
        );
        assert_eq!(
            client.send_e2ee_group_gif("g5001", 100, payload.clone(), ext.clone()).await.unwrap()["path"],
            "/api/e2ee/pc/group/gif"
        );
        assert_eq!(
            client.send_e2ee_group_contact("g5001", 100, payload.clone(), ext.clone()).await.unwrap()["path"],
            "/api/e2ee/pc/group/contact"
        );
        assert_eq!(
            client.send_e2ee_group_forward("g5001", 100, payload, ext, Some("chat.video.msg")).await.unwrap()["path"],
            "/api/e2ee/pc/group/forward"
        );
        assert_eq!(
            client.undo_e2ee_group_message("g5001", "901", "101").await.unwrap()["path"],
            "/api/e2ee/pc/group/undoMsg"
        );
        assert_eq!(
            client.multi_undo_e2ee_group_messages("g5001", &[UndoTarget { cli_msg_id: "102".into(), cli_msg_id_undo: "101".into(), global_msg_id: "901".into() }]).await.unwrap()["path"],
            "/api/e2ee/pc/group/multiUndoMsg"
        );
        assert_eq!(
            client.delete_e2ee_group_message("g5001", &[DeleteMessageTarget { cli_msg_id: "101".into(), msg_id: "901".into(), uid_from: "222222".into(), thread_id: "g5001".into(), thread_type: ThreadType::Group }], true).await.unwrap()["path"],
            "/api/e2ee/pc/group/deleteMsg"
        );
        assert_eq!(
            client.delete_e2ee_group_conversation("g5001", "101", "901", "222222").await.unwrap()["path"],
            "/api/e2ee/pc/group/deleteConv"
        );
        let ack_items = vec![serde_json::json!({ "cmi": "101", "gmi": "901", "si": "222222", "di": "5001" })];
        assert_eq!(
            client.send_e2ee_group_delivered(&ack_items).await.unwrap()["path"],
            "/api/e2ee/pc/t/group/delivered"
        );
        assert_eq!(
            client.send_e2ee_group_seen(&ack_items).await.unwrap()["path"],
            "/api/e2ee/pc/t/group/seen"
        );

        let seen_paths = srv.await.unwrap();
        assert_eq!(seen_paths.len(), expected_paths.len());
        drop(chat_listener);
        let _ = test_client_with_group_e2e_base(&format!("http://{group_addr}"));
    }
}
