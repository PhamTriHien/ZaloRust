use std::collections::{HashMap, HashSet};

use chrono::{Duration as ChronoDuration, Local, Timelike, Utc};

use crate::client::ZaloClient;
use crate::crypto;
use crate::error::{Result, ZaloError};
use crate::models::{
    ArchivedChatItem, ArchivedChatListResponse, AutoDeleteConv, AutoReplyItem,
    BlockSharingConvItem, BoardTopic, BoardTopicRef, ClearUnreadEntry, ConversationLabelsResponse,
    CreateTodoInput, DeleteMessageEvent, FallbackLpResponse, GetMuteResponse,
    GetPinConversationsResponse, GetUnreadMarkResponse, HiddenConversationsResponse,
    MediaStoreItem, MediaStoreListResponse, MediaStorePreviewResponse, MuteAction, MuteDuration,
    PinBoardTopicOptions, PinnedTopicItem, PinnedTopicsResponse, PreloadLastMessagesResponse,
    QuickMessageItem, RecentKeywordItem, RecentSearchItem, RecentSearchListResponse, ReminderItem,
    ReminderResponses, SetMuteParams, StatusResponse, ThreadType, TodoItem, TodoVerifyResponse,
    UndoEvent, UnreadMarkData, UnreadMarkUpdateData, UnreadMarkUpdateResponse, UpdateTodoInput,
    ZaloMessage, ZpwServiceMap, de_bool_from_any, split_raw_messages,
};

/// Maximum number of per-thread cursors sent to `/api/preloadconvers/get-last-msgs`.
pub const MAX_PRELOAD_PREVIEW_CURSORS: usize = 40;

/// Response from `/api/conv/cm/grOfl` listing group IDs with missed offline messages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OfflineGroupsResponse {
    /// Deduplicated group IDs (without leading `'g'`).
    pub grids: Vec<String>,
    /// Whether older offline group entries were evicted on the server.
    pub evict: bool,
}

/// Caps preload preview cursors to `max_entries`, keeping entries with the largest numeric cursor first.
pub fn cap_preview_cursors(
    cursors: &HashMap<String, String>,
    max_entries: usize,
) -> HashMap<String, String> {
    if max_entries == 0 {
        return HashMap::new();
    }
    if cursors.len() <= max_entries {
        return cursors.clone();
    }
    let mut entries: Vec<(&String, &String)> = cursors.iter().collect();
    entries.sort_by(|(k1, v1), (k2, v2)| {
        let n1 = v1.trim().parse::<u128>().unwrap_or(0);
        let n2 = v2.trim().parse::<u128>().unwrap_or(0);
        n2.cmp(&n1).then_with(|| k1.cmp(k2))
    });
    entries
        .into_iter()
        .take(max_entries)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Parses a `/api/conv/cm/grOfl` response payload into [`OfflineGroupsResponse`].
pub fn parse_offline_groups_response(val: &serde_json::Value) -> OfflineGroupsResponse {
    let owned_inner = val.get("data").and_then(|v| match v {
        serde_json::Value::Object(_) => Some(v.clone()),
        serde_json::Value::String(s) if !s.trim().is_empty() => {
            serde_json::from_str::<serde_json::Value>(s.trim()).ok()
        }
        _ => None,
    });
    let src = owned_inner.as_ref().unwrap_or(val);

    let mut grids = Vec::new();
    let mut seen = HashSet::new();
    if let Some(arr) = src.get("grids").and_then(|v| v.as_array()) {
        for item in arr {
            let raw = match item {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => {
                    if let Some(u) = n.as_u64() {
                        u.to_string()
                    } else if let Some(i) = n.as_i64() {
                        i.to_string()
                    } else {
                        continue;
                    }
                }
                _ => continue,
            };
            let trimmed = raw.trim();
            let cleaned = trimmed.strip_prefix('g').unwrap_or(trimmed).trim();
            if !cleaned.is_empty() && cleaned != "0" && seen.insert(cleaned.to_string()) {
                grids.push(cleaned.to_string());
            }
        }
    }

    let evict = match src.get("evict") {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .map(|v| v != 0)
            .or_else(|| n.as_u64().map(|v| v != 0))
            .or_else(|| n.as_f64().map(|v| v != 0.0))
            .unwrap_or(false),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        }
        _ => false,
    };

    OfflineGroupsResponse { grids, evict }
}

impl ZaloClient {
    /// Lists pinned conversation IDs (`/api/pinconvers/list`).
    pub async fn get_pin_conversations(&self) -> Result<GetPinConversationsResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/pinconvers/list");
        let params = serde_json::json!({
            "imei": self.imei(),
        });
        self.get_encrypted_json(&url_str, &params, &[]).await
    }

    /// Pins or unpins one or more conversations (`/api/pinconvers/updatev2`).
    pub async fn set_pinned_conversations(
        &self,
        pinned: bool,
        thread_ids: &[&str],
        thread_type: ThreadType,
    ) -> Result<()> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/pinconvers/updatev2");
        let prefix = match thread_type {
            ThreadType::Group => "g",
            ThreadType::User => "u",
        };
        let conversations: Vec<String> = thread_ids.iter().map(|id| format!("{prefix}{id}")).collect();
        let params = serde_json::json!({
            "actionType": if pinned { 1 } else { 2 },
            "conversations": conversations,
        });
        let _ = self.post_encrypted_value(&url_str, &params, &[]).await?;
        Ok(())
    }

    /// Lists muted direct and group conversations (`/api/social/profile/getmute`).
    pub async fn get_mute(&self) -> Result<GetMuteResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/getmute");
        let params = serde_json::json!({
            "imei": self.imei(),
        });
        self.get_encrypted_json(&url_str, &params, &[]).await
    }

    /// Mutes or unmutes a conversation (`/api/social/profile/setmute`).
    pub async fn set_mute(
        &self,
        params: &SetMuteParams,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<()> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/setmute");

        let mute_duration: i64 = match params.action {
            MuteAction::Unmute => -1,
            MuteAction::Mute => match params.duration {
                MuteDuration::Forever => -1,
                MuteDuration::OneHour => 3600,
                MuteDuration::FourHours => 14400,
                MuteDuration::Seconds(s) => s,
                MuteDuration::Until8Am => seconds_until_next_8am(),
            },
        };

        let request_params = serde_json::json!({
            "toid": thread_id,
            "duration": mute_duration,
            "action": params.action as i32,
            "startTime": Utc::now().timestamp(),
            "muteType": if thread_type == ThreadType::User { 1 } else { 2 },
            "imei": self.imei(),
        });
        let _ = self
            .post_encrypted_value(&url_str, &request_params, &[])
            .await?;
        Ok(())
    }

    /// Lists conversations marked as unread (`/api/conv/getUnreadMark`).
    pub async fn get_unread_mark(&self) -> Result<GetUnreadMarkResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/conv/getUnreadMark");
        let params = serde_json::json!({});
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_unread_mark_response(val)
    }

    /// Marks a conversation as unread (`/api/conv/addUnreadMark`).
    pub async fn add_unread_mark(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<UnreadMarkUpdateResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/conv/addUnreadMark");
        let ts = Utc::now().timestamp_millis();
        let entry = serde_json::json!([{
            "id": thread_id,
            "cliMsgId": ts.to_string(),
            "fromUid": "0",
            "ts": ts,
        }]);

        let inner_param = match thread_type {
            ThreadType::Group => serde_json::json!({
                "convsGroup": entry,
                "convsUser": [],
                "imei": self.imei(),
            }),
            ThreadType::User => serde_json::json!({
                "convsUser": entry,
                "convsGroup": [],
                "imei": self.imei(),
            }),
        };

        let request_params = serde_json::json!({
            "param": inner_param.to_string(),
        });
        let val = self
            .post_encrypted_value(&url_str, &request_params, &[])
            .await?;
        parse_unread_update_response(val)
    }

    /// Clears the unread mark from a conversation (`/api/conv/removeUnreadMark`).
    pub async fn remove_unread_mark(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<UnreadMarkUpdateResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/conv/removeUnreadMark");
        let ts = Utc::now().timestamp_millis();
        let data_arr = serde_json::json!([{
            "id": thread_id,
            "ts": ts,
        }]);

        let inner_param = match thread_type {
            ThreadType::Group => serde_json::json!({
                "convsGroup": [thread_id],
                "convsUser": [],
                "convsGroupData": data_arr,
                "convsUserData": [],
            }),
            ThreadType::User => serde_json::json!({
                "convsUser": [thread_id],
                "convsGroup": [],
                "convsUserData": data_arr,
                "convsGroupData": [],
            }),
        };

        let request_params = serde_json::json!({
            "param": inner_param.to_string(),
        });
        let val = self
            .post_encrypted_value(&url_str, &request_params, &[])
            .await?;
        parse_unread_update_response(val)
    }

    /// Preloads latest user and group conversation preview messages (`/api/preloadconvers/get-last-msgs`).
    pub async fn get_last_messages_for_preview(&self) -> Result<PreloadLastMessagesResponse> {
        self.get_last_messages_for_preview_with_cursors(&HashMap::new())
            .await
    }

    /// Preloads latest conversation preview messages using per-thread cursor map `cursors`.
    pub async fn get_last_messages_for_preview_with_cursors(
        &self,
        cursors: &HashMap<String, String>,
    ) -> Result<PreloadLastMessagesResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/preloadconvers/get-last-msgs");
        let capped = cap_preview_cursors(cursors, MAX_PRELOAD_PREVIEW_CURSORS);
        let cursors_json = serde_json::to_string(&capped)?;
        let params = serde_json::json!({
            "threadIdLocalMsgId": cursors_json,
            "imei": self.imei(),
        });
        let val = match self.get_encrypted_value(&url_str, &params, &[]).await {
            Ok(v) => v,
            Err(err @ ZaloError::Api {
                code: Some(431 | 414),
                ..
            }) if !capped.is_empty() => {
                tracing::warn!(
                    error = %err,
                    cursor_count = capped.len(),
                    "get-last-msgs failed with HTTP 414/431; retrying once with empty cursor map"
                );
                let retry_params = serde_json::json!({
                    "threadIdLocalMsgId": "{}",
                    "imei": self.imei(),
                });
                self.get_encrypted_value(&url_str, &retry_params, &[]).await?
            }
            Err(err) => return Err(err),
        };
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(PreloadLastMessagesResponse::default());
        };
        Ok(parse_preload_last_messages(self.uid(), &parsed))
    }

    /// Fetches group IDs with missed offline messages (`/api/conv/cm/grOfl`).
    pub async fn get_groups_with_offline_messages(
        &self,
        queue_info: &str,
        last_act_id: &str,
    ) -> Result<OfflineGroupsResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/conv/cm/grOfl");
        let trimmed_act = last_act_id.trim();
        let normalized_last_act_id = if trimmed_act.is_empty() || trimmed_act == "0" {
            "1"
        } else {
            trimmed_act
        };
        let params = serde_json::json!({
            "queueInfo": queue_info.trim(),
            "lastActId": normalized_last_act_id,
            "lastMsgId": "-1",
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(OfflineGroupsResponse::default());
        };
        Ok(parse_offline_groups_response(&parsed))
    }

    /// Preloads last-seen timestamps for a batch of groups and 1-1 user threads (`/api/preloadconvers/get-last-seen`).
    pub async fn get_last_seen_batch(
        &self,
        group_ids: &[&str],
        user_ids: &[&str],
    ) -> Result<serde_json::Value> {
        let clean_groups: Vec<&str> = group_ids
            .iter()
            .map(|id| id.strip_prefix('g').unwrap_or(id).trim())
            .filter(|id| !id.is_empty())
            .collect();
        let clean_users: Vec<&str> = user_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        if clean_groups.is_empty() && clean_users.is_empty() {
            return Ok(serde_json::json!({}));
        }
        let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
        let url_str = format!("{base}/api/preloadconvers/get-last-seen");
        let params = build_last_seen_batch_params(&clean_groups, &clean_users);
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        Ok(parse_value_if_json_str(val)?.unwrap_or(serde_json::Value::Null))
    }

    /// Fetches media/file/link preview items from Zalo's media store (`/api/mediastore/preview` or `/api/media/oneone/preview`).
    pub async fn get_media_store_preview(
        &self,
        thread_id: &str,
        is_cloud: bool,
        limit: u32,
    ) -> Result<MediaStorePreviewResponse> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if !is_cloud && clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        let (url_str, params) = if is_cloud {
            let base = ZpwServiceMap::pick(
                &self.service_map().media_store_send2me,
                "media_store_send2me",
            )?;
            (
                format!("{base}/api/media/oneone/preview"),
                serde_json::json!({ "limit": limit }),
            )
        } else {
            let base = ZpwServiceMap::pick(&self.service_map().media_store, "media_store")?;
            (
                format!("{base}/api/mediastore/preview"),
                serde_json::json!({
                    "group_id": clean_id,
                    "limit": limit,
                    "imei": self.imei(),
                }),
            )
        };
        let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let url = self
            .http
            .make_url(&url_str, &[("params", encrypted.as_str())], true)?;
        let resp = self.http.post_form(url, &[], None).await?;
        let val = self
            .http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await?;
        parse_media_store_preview(val)
    }

    fn pick_media_store_base(&self, use_cloud: bool) -> Result<&str> {
        if use_cloud
            && let Some(url) = self
                .service_map()
                .media_store_send2me
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .find(|s| !s.is_empty())
        {
            return Ok(url);
        }
        ZpwServiceMap::pick(&self.service_map().media_store, "media_store")
    }

    /// Lists paginated media/file/link items from Zalo's media store (`/api/mediastore/list` or `/api/media/oneone/list`).
    pub async fn get_media_store_list(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        is_cloud: bool,
        media_type: &str,
        limit: Option<u32>,
        last_id: Option<&str>,
    ) -> Result<MediaStoreListResponse> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        let send2me_id = self.login_info().send2me_id.trim();
        let use_cloud = is_cloud || (!send2me_id.is_empty() && clean_id == send2me_id);
        if !use_cloud && clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        if thread_type == ThreadType::User && !use_cloud {
            return Ok(MediaStoreListResponse::default());
        }
        let normalized_media_type = normalize_media_store_type(media_type);
        let mut params = serde_json::Map::new();
        params.insert("media_type".into(), serde_json::json!(normalized_media_type));
        if let Some(lim) = limit {
            params.insert("limit".into(), serde_json::json!(lim));
        }
        if let Some(lid) = last_id.filter(|s| !s.trim().is_empty()) {
            params.insert("last_id".into(), serde_json::json!(lid.trim()));
        }
        let base = self.pick_media_store_base(use_cloud)?;
        let url_str = if use_cloud {
            format!("{base}/api/media/oneone/list")
        } else {
            params.insert("group_id".into(), serde_json::json!(clean_id));
            params.insert("imei".into(), serde_json::json!(self.imei()));
            format!("{base}/api/mediastore/list")
        };
        let val = self
            .get_encrypted_value(&url_str, &serde_json::Value::Object(params), &[])
            .await?;
        parse_media_store_preview(val)
    }

    /// Removes a media/file/link item from Zalo's media store (`/api/mediastore/remove` or `/api/media/oneone/remove`).
    pub async fn remove_media_store_item(
        &self,
        thread_id: &str,
        is_cloud: bool,
        media_type: &str,
        media_id: &str,
    ) -> Result<StatusResponse> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        let send2me_id = self.login_info().send2me_id.trim();
        let use_cloud = is_cloud || (!send2me_id.is_empty() && clean_id == send2me_id);
        let clean_media_id = media_id.trim();
        let normalized_type = normalize_media_store_type(media_type);
        if clean_media_id.is_empty() || normalized_type.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing media_type or media_id for remove_media_store_item".into(),
            ));
        }
        if !use_cloud && clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        let base = self.pick_media_store_base(use_cloud)?;
        let (url_str, params) =
            build_remove_media_store_params(base, clean_id, use_cloud, normalized_type, clean_media_id);
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Fetches all conversation labels and assignments (`/api/convlabel/get`).
    pub async fn get_conversation_labels(&self) -> Result<ConversationLabelsResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().label, "label")?;
        let url_str = format!("{base}/api/convlabel/get");
        let params = serde_json::json!({
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(ConversationLabelsResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Updates conversation label definitions and assignments (`/api/convlabel/update`).
    pub async fn update_conversation_labels(
        &self,
        label_data_json: &str,
        version: i64,
    ) -> Result<serde_json::Value> {
        let base = ZpwServiceMap::pick(&self.service_map().label, "label")?;
        let url_str = format!("{base}/api/convlabel/update");
        let params = serde_json::json!({
            "labelData": label_data_json,
            "version": version,
            "imei": self.imei(),
        });
        self.post_encrypted_value(&url_str, &params, &[]).await
    }

    /// Creates a conversation label using Labels v2 (`/api/convlabel/manage/add`).
    pub async fn add_conversation_label_v2(
        &self,
        text: &str,
        color: &str,
        emoji: &str,
        add: &[String],
    ) -> Result<ConversationLabelsResponse> {
        let clean_text = text.trim();
        if clean_text.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Label text cannot be empty".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().label, "label")?;
        let url_str = format!("{base}/api/convlabel/manage/add");
        let label_info = serde_json::json!({
            "text": clean_text,
            "color": color,
            "emoji": emoji,
        })
        .to_string();
        let params = serde_json::json!({
            "labelInfo": label_info,
            "add": add,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(ConversationLabelsResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Updates a conversation label using Labels v2 (`/api/convlabel/manage/update`).
    #[allow(clippy::too_many_arguments)]
    pub async fn update_conversation_label_v2(
        &self,
        id: &str,
        text: &str,
        color: &str,
        emoji: &str,
        offset: i32,
        add: &[String],
        remove: &[String],
    ) -> Result<ConversationLabelsResponse> {
        let clean_id = id.trim();
        if clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Label id cannot be empty".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().label, "label")?;
        let url_str = format!("{base}/api/convlabel/manage/update");
        let label_info = serde_json::json!({
            "id": clean_id,
            "text": text.trim(),
            "color": color,
            "emoji": emoji,
            "offset": offset,
        })
        .to_string();
        let params = serde_json::json!({
            "labelInfo": label_info,
            "add": add,
            "remove": remove,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(ConversationLabelsResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Deletes conversation labels using Labels v2 (`/api/convlabel/manage/delete`).
    pub async fn delete_conversation_labels_v2(
        &self,
        label_ids: &[i64],
    ) -> Result<ConversationLabelsResponse> {
        if label_ids.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "label_ids cannot be empty".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().label, "label")?;
        let url_str = format!("{base}/api/convlabel/manage/delete");
        let params = serde_json::json!({
            "labelIds": label_ids,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(ConversationLabelsResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Reorders conversation labels using Labels v2 (`/api/convlabel/manage/reorder`).
    pub async fn reorder_conversation_labels_v2(
        &self,
        items: &[(i64, i32)],
    ) -> Result<ConversationLabelsResponse> {
        if items.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "items cannot be empty".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().label, "label")?;
        let url_str = format!("{base}/api/convlabel/manage/reorder");
        let ls_items: Vec<serde_json::Value> = items
            .iter()
            .map(|(id, offset)| serde_json::json!({ "id": id, "offset": offset }))
            .collect();
        let params = serde_json::json!({
            "lsLabelInfo": serde_json::Value::Array(ls_items).to_string(),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(ConversationLabelsResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    fn friend_board_base(&self) -> Option<&str> {
        self.service_map()
            .friend_board
            .first()
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn effective_lang(&self) -> &str {
        let lang = self.language().trim();
        if lang.is_empty() { "vi" } else { lang }
    }

    /// Lists pinned board topics / notes for a Group (`/api/board/pin/list`) or 1-1 (`/api/friendboard/list` or `/api/board/oneone/list`) thread.
    pub async fn get_pinned_topics(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<Vec<PinnedTopicItem>> {
        self.get_pinned_topics_with_version(thread_id, thread_type, 0)
            .await
            .map(|res| res.items)
    }

    /// Lists pinned board topics / notes with incremental `boardVersion` / `version` support (`265` = up-to-date).
    pub async fn get_pinned_topics_with_version(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        board_version: i64,
    ) -> Result<PinnedTopicsResponse> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        let (url_str, params) = self.build_get_pinned_topics_request(clean_id, thread_type, board_version)?;
        match self.get_encrypted_value(&url_str, &params, &[]).await {
            Ok(val) => parse_pinned_topics_response(val, board_version),
            Err(ZaloError::Api { code: Some(265), .. }) => Ok(PinnedTopicsResponse {
                board_version,
                up_to_date: true,
                ..Default::default()
            }),
            Err(err) => Err(err),
        }
    }

    fn build_get_pinned_topics_request(
        &self,
        clean_id: &str,
        thread_type: ThreadType,
        board_version: i64,
    ) -> Result<(String, serde_json::Value)> {
        match thread_type {
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
                Ok((
                    format!("{base}/api/board/pin/list"),
                    serde_json::json!({
                        "groupId": clean_id,
                        "boardVersion": board_version,
                        "imei": self.imei(),
                    }),
                ))
            }
            ThreadType::User => {
                if let Some(fb_base) = self.friend_board_base() {
                    Ok((
                        format!("{fb_base}/api/friendboard/list"),
                        serde_json::json!({
                            "conversationId": clean_id,
                            "version": board_version,
                        }),
                    ))
                } else {
                    let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
                    let object_data = serde_json::json!({
                        "uid": clean_id,
                        "board_type": 0,
                        "page": 1,
                        "count": 50,
                        "last_id": 0,
                        "last_type": 0,
                    });
                    Ok((
                        format!("{base}/api/board/oneone/list"),
                        serde_json::json!({
                            "objectData": object_data.to_string(),
                        }),
                    ))
                }
            }
        }
    }

    /// Reorders pinned topics in a Group thread (`POST /api/board/pin/update`).
    pub async fn reorder_group_pinned_topics(
        &self,
        group_id: &str,
        topics: &[BoardTopicRef],
        board_version: i64,
    ) -> Result<PinnedTopicsResponse> {
        let clean_gid = clean_non_empty_id(group_id, "group_id")?;
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let url_str = format!("{base}/api/board/pin/update");
        let params = serde_json::json!({
            "groupId": clean_gid,
            "topics": topics,
            "boardVersion": board_version,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_pinned_topics_response(val, board_version)
    }

    /// Unpins multiple topics at once in a Group thread (`GET /api/board/multi_unpin`).
    pub async fn multi_unpin_group_topics(
        &self,
        group_id: &str,
        topics: &[BoardTopicRef],
        board_version: i64,
    ) -> Result<PinnedTopicsResponse> {
        let clean_gid = clean_non_empty_id(group_id, "group_id")?;
        if topics.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing topics for multi_unpin_group_topics".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let url_str = format!("{base}/api/board/multi_unpin");
        let params = serde_json::json!({
            "grid": clean_gid,
            "topics": topics,
            "boardVersion": board_version,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_pinned_topics_response(val, board_version)
    }

    /// Reorders pinned topics in a 1-1 friend conversation (`GET /api/friendboard/reorder`).
    pub async fn reorder_friend_pinned_topics(
        &self,
        conv_id: &str,
        topics: &[BoardTopicRef],
        version: i64,
    ) -> Result<PinnedTopicsResponse> {
        let clean_id = clean_non_empty_id(conv_id, "conv_id")?;
        let base = self
            .friend_board_base()
            .ok_or_else(|| ZaloError::api(None, "Missing friend_board endpoint in zpw_service_map_v3"))?;
        let url_str = format!("{base}/api/friendboard/reorder");
        let params = serde_json::json!({
            "conversationId": clean_id,
            "topics": topics,
            "version": version,
            "lang": self.effective_lang(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_pinned_topics_response(val, version)
    }

    /// Unpins multiple topics in a 1-1 friend conversation (`GET /api/friendboard/multi_unpin`).
    pub async fn multi_unpin_friend_topics(
        &self,
        conv_id: &str,
        topics: &[BoardTopicRef],
        version: i64,
    ) -> Result<PinnedTopicsResponse> {
        let clean_id = clean_non_empty_id(conv_id, "conv_id")?;
        if topics.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing topics for multi_unpin_friend_topics".into(),
            ));
        }
        let base = self
            .friend_board_base()
            .ok_or_else(|| ZaloError::api(None, "Missing friend_board endpoint in zpw_service_map_v3"))?;
        let url_str = format!("{base}/api/friendboard/multi_unpin");
        let params = serde_json::json!({
            "conversationId": clean_id,
            "topics": topics,
            "version": version,
            "lang": self.effective_lang(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_pinned_topics_response(val, version)
    }

    /// Creates or pins a topic/message on a Group or 1-1 board.
    pub async fn pin_board_topic(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        options: &PinBoardTopicOptions,
    ) -> Result<serde_json::Value> {
        let pin = options
            .params
            .get("needPin")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        self.pin_board_topic_with_pin(thread_id, thread_type, options, pin)
            .await
    }

    /// Creates or pins a topic/message on a Group or 1-1 board with explicit pin state `pin`.
    pub async fn pin_board_topic_with_pin(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        options: &PinBoardTopicOptions,
        pin: bool,
    ) -> Result<serde_json::Value> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        let normalized_params = normalize_board_pin_params(&options.params);
        match thread_type {
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
                if let Some(topic_id) = options.topic_id.as_deref().filter(|s| !s.is_empty()) {
                    let url_str = format!("{base}/api/board/pinv2");
                    let params = serde_json::json!({
                        "grid": clean_id,
                        "topicId": topic_id,
                        "type": options.topic_type,
                    });
                    self.get_encrypted_value(&url_str, &params, &[]).await
                } else {
                    let url_str = format!("{base}/api/board/topic/createv2");
                    let params_str = match &normalized_params {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let body = serde_json::json!({
                        "grid": clean_id,
                        "type": options.topic_type,
                        "color": options.color.unwrap_or(-16_777_216),
                        "emoji": options.emoji.as_deref().unwrap_or(""),
                        "startTime": options.start_time.unwrap_or(-1),
                        "duration": options.duration.unwrap_or(-1),
                        "params": params_str,
                        "pinAct": if pin { 1 } else { 0 },
                        "repeat": options.repeat.unwrap_or(0),
                        "src": 0,
                        "imei": self.imei(),
                    });
                    self.post_encrypted_value(&url_str, &body, &[]).await
                }
            }
            ThreadType::User => {
                if let Some(fb_base) = self.friend_board_base() {
                    let url_str = format!("{fb_base}/api/friendboard/create");
                    let params = build_friendboard_create_params(
                        clean_id,
                        self.uid(),
                        options,
                        &normalized_params,
                        self.effective_lang(),
                    );
                    self.get_encrypted_value(&url_str, &params, &[]).await
                } else {
                    let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
                    let url_str = format!("{base}/api/board/oneone/create");
                    let object_data = serde_json::json!({
                        "toUid": clean_id,
                        "type": options.topic_type,
                        "color": options.color.unwrap_or(-16_777_216),
                        "emoji": options.emoji.as_deref().unwrap_or(""),
                        "startTime": options.start_time.unwrap_or(-1),
                        "duration": options.duration.unwrap_or(-1),
                        "params": normalized_params,
                        "needPin": pin,
                        "repeat": options.repeat.unwrap_or(0),
                        "creatorUid": self.uid(),
                        "src": 0,
                    });
                    let body = serde_json::json!({
                        "objectData": object_data.to_string(),
                        "imei": self.imei(),
                    });
                    self.post_encrypted_value(&url_str, &body, &[]).await
                }
            }
        }
    }

    /// Unpins a board topic/reminder in a Group (`/api/board/unpinv2`) or 1-1 (`/api/friendboard/multi_unpin` or `/api/board/oneone/remove`) thread.
    pub async fn unpin_board_topic(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        topic_id: &str,
        topic_type: i32,
        board_version: i64,
    ) -> Result<serde_json::Value> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_id.is_empty() || topic_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id or topic_id".into(),
            ));
        }
        match thread_type {
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
                let url_str = format!("{base}/api/board/unpinv2");
                let params = serde_json::json!({
                    "grid": clean_id,
                    "imei": self.imei(),
                    "topic": {
                        "topicId": topic_id,
                        "topicType": topic_type,
                    },
                    "boardVersion": board_version,
                });
                self.get_encrypted_value(&url_str, &params, &[]).await
            }
            ThreadType::User => {
                if let Some(fb_base) = self.friend_board_base() {
                    let url_str = format!("{fb_base}/api/friendboard/multi_unpin");
                    let params = serde_json::json!({
                        "conversationId": clean_id,
                        "topics": [{
                            "topicId": topic_id.trim(),
                            "topicType": topic_type,
                        }],
                        "version": board_version,
                        "lang": self.effective_lang(),
                    });
                    self.get_encrypted_value(&url_str, &params, &[]).await
                } else {
                    let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
                    let url_str = format!("{base}/api/board/oneone/remove");
                    let body = serde_json::json!({
                        "uid": clean_id,
                        "reminderId": topic_id,
                    });
                    self.post_encrypted_value(&url_str, &body, &[]).await
                }
            }
        }
    }

    /// Lists group notice-board items (`/api/board/list`).
    pub async fn list_board_items(
        &self,
        group_id: &str,
        board_type: i32,
        page: u32,
        count: u32,
        last_id: &str,
        last_type: i32,
    ) -> Result<Vec<BoardTopic>> {
        let clean_gid = group_id.strip_prefix('g').unwrap_or(group_id).trim();
        if clean_gid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing group_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let url_str = format!("{base}/api/board/list");
        let params = build_list_board_items_params(
            clean_gid,
            board_type,
            page,
            count,
            last_id,
            last_type,
            self.imei(),
        );
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_board_entries(val, &["items", "topics", "data"])
    }

    /// Lists calendar/event reminders in a Group (`/api/board/listReminder`) or 1-1 (`/api/board/oneone/list`) thread.
    pub async fn list_reminders(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        page: u32,
        count: u32,
    ) -> Result<Vec<ReminderItem>> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let (path, params) = build_list_reminders_params(clean_id, thread_type, page, count, self.imei());
        let url_str = format!("{base}{path}");
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_reminders(val)
    }

    /// Fetches full details for a single reminder/topic event (`/api/board/topic/getReminder`).
    pub async fn get_reminder_detail(&self, event_id: &str) -> Result<ReminderItem> {
        let clean_event_id = clean_non_empty_id(event_id, "event_id")?;
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let url_str = format!("{base}/api/board/topic/getReminder");
        let params = serde_json::json!({
            "eventId": clean_event_id,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let mut item: ReminderItem = parse_single_struct(val, &["topic", "reminder", "event", "data"])?;
        normalize_reminder_repeat(&mut item);
        Ok(item)
    }

    /// Creates a group board note (`/api/board/topic/createv2`).
    pub async fn create_board_note(
        &self,
        group_id: &str,
        title: &str,
        pin: bool,
    ) -> Result<BoardTopic> {
        let clean_gid = group_id.strip_prefix('g').unwrap_or(group_id).trim();
        if clean_gid.is_empty() || title.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing group_id or title for create_board_note".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let url_str = format!("{base}/api/board/topic/createv2");
        let params = serde_json::json!({
            "grid": clean_gid,
            "type": 0,
            "color": -16_777_216,
            "emoji": "",
            "startTime": -1,
            "duration": -1,
            "params": serde_json::json!({ "title": title }).to_string(),
            "repeat": 0,
            "pinAct": if pin { 1 } else { 0 },
            "imei": self.imei(),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_single_struct(val, &["topic", "data"])
    }

    /// Updates an existing group board note (`/api/board/topic/updatev2`).
    pub async fn update_board_note(
        &self,
        group_id: &str,
        topic_id: &str,
        title: &str,
        pin: bool,
    ) -> Result<BoardTopic> {
        let clean_gid = group_id.strip_prefix('g').unwrap_or(group_id).trim();
        let clean_tid = topic_id.trim();
        if clean_gid.is_empty() || clean_tid.is_empty() || title.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing group_id, topic_id, or title for update_board_note".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let url_str = format!("{base}/api/board/topic/updatev2");
        let params = build_update_board_note_params(clean_gid, clean_tid, title, pin, self.imei());
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_single_struct(val, &["topic", "data"])
    }

    /// Creates a reminder on a Group (`/api/board/topic/createv2`) or 1-1 (`/api/board/oneone/create`) board.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_reminder(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        title: &str,
        start_time: i64,
        repeat: i32,
        emoji: &str,
        pin: bool,
    ) -> Result<ReminderItem> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_id.is_empty() || title.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id or title for create_reminder".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let (path, body) = build_create_reminder_params(
            clean_id,
            thread_type,
            title,
            start_time,
            repeat,
            emoji,
            pin,
            self.uid(),
            self.imei(),
        );
        let url_str = format!("{base}{path}");
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_single_struct(val, &["topic", "reminder", "data"])
    }

    /// Updates a reminder on a Group (`/api/board/topic/updatev2`) or 1-1 (`/api/board/oneone/update`) board.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_reminder(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        topic_id: &str,
        title: &str,
        start_time: i64,
        repeat: i32,
        emoji: &str,
        pin: bool,
    ) -> Result<ReminderItem> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        let clean_topic_id = topic_id.trim();
        if clean_id.is_empty() || clean_topic_id.is_empty() || title.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id, topic_id, or title for update_reminder".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let (path, body) = build_update_reminder_params(
            clean_id,
            thread_type,
            clean_topic_id,
            title,
            start_time,
            repeat,
            emoji,
            pin,
            self.uid(),
            self.imei(),
        );
        let url_str = format!("{base}{path}");
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_single_struct(val, &["topic", "reminder", "data"])
    }

    /// Removes a board topic/reminder in a Group (`/api/board/topic/remove`) or 1-1 (`/api/board/oneone/remove`) thread.
    pub async fn remove_board_topic(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        topic_id: &str,
    ) -> Result<StatusResponse> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_id.is_empty() || topic_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id or topic_id".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let val = match thread_type {
            ThreadType::Group => {
                let url_str = format!("{base}/api/board/topic/remove");
                let body = serde_json::json!({
                    "grid": clean_id,
                    "topicId": topic_id.trim(),
                    "imei": self.imei(),
                });
                self.post_encrypted_value(&url_str, &body, &[]).await?
            }
            ThreadType::User => {
                let url_str = format!("{base}/api/board/oneone/remove");
                let body = serde_json::json!({
                    "uid": clean_id,
                    "reminderId": topic_id.trim(),
                });
                self.post_encrypted_value(&url_str, &body, &[]).await?
            }
        };
        parse_status_response(val)
    }

    /// Responds to a group reminder event (`/api/board/topic/updateEventResponse`).
    pub async fn respond_reminder(
        &self,
        group_id: &str,
        event_id: &str,
        response_type: i32,
    ) -> Result<StatusResponse> {
        let clean_gid = group_id.strip_prefix('g').unwrap_or(group_id).trim();
        if clean_gid.is_empty() || event_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing group_id or event_id".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let url_str = format!("{base}/api/board/topic/updateEventResponse");
        let body = serde_json::json!({
            "grid": clean_gid,
            "type": response_type,
            "eventId": event_id.trim(),
            "imei": self.imei(),
        });
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_status_response(val)
    }

    /// Lists accept/reject member UIDs for a reminder event (`/api/board/topic/listResponseEvent`).
    pub async fn list_reminder_responses(&self, event_id: &str) -> Result<ReminderResponses> {
        let clean_event_id = event_id.trim();
        if clean_event_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing event_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_board, "group_board")?;
        let url_str = format!("{base}/api/board/topic/listResponseEvent");
        let params = serde_json::json!({
            "eventId": clean_event_id,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_reminder_responses(val)
    }

    /// Lists quick-message shortcuts (`/api/quickmessage/list`).
    pub async fn list_quick_messages(
        &self,
        version: i64,
        lang: i32,
    ) -> Result<Vec<QuickMessageItem>> {
        let base = ZpwServiceMap::pick(&self.service_map().quick_message, "quick_message")?;
        let url_str = format!("{base}/api/quickmessage/list");
        let params = serde_json::json!({
            "version": version,
            "lang": lang,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_lenient_vec(val, &["items", "list", "data"])
    }

    /// Creates a quick-message shortcut (`/api/quickmessage/create`).
    pub async fn create_quick_message(
        &self,
        keyword: &str,
        message: &str,
        media: Option<&serde_json::Value>,
        msg_type: i32,
    ) -> Result<QuickMessageItem> {
        if keyword.trim().is_empty() && message.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Quick message keyword or message is required".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().quick_message, "quick_message")?;
        let url_str = format!("{base}/api/quickmessage/create");
        let params = serde_json::json!({
            "keyword": keyword,
            "message": message,
            "media": media.cloned().unwrap_or(serde_json::Value::Null),
            "type": msg_type,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_single_struct(val, &["item", "data"])
    }

    /// Updates an existing quick-message shortcut (`/api/quickmessage/update`).
    pub async fn update_quick_message(
        &self,
        item_id: &str,
        keyword: &str,
        message: &str,
        media: Option<&serde_json::Value>,
        msg_type: i32,
    ) -> Result<StatusResponse> {
        if item_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing item_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().quick_message, "quick_message")?;
        let url_str = format!("{base}/api/quickmessage/update");
        let params = serde_json::json!({
            "itemId": item_id.trim(),
            "keyword": keyword,
            "message": message,
            "media": media.cloned().unwrap_or(serde_json::Value::Null),
            "type": msg_type,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Deletes one or more quick-message shortcuts (`/api/quickmessage/delete`).
    pub async fn delete_quick_messages(&self, item_ids: &[&str]) -> Result<StatusResponse> {
        if item_ids.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing item_ids".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().quick_message, "quick_message")?;
        let url_str = format!("{base}/api/quickmessage/delete");
        let params = serde_json::json!({
            "itemIds": item_ids,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Lists hidden (PIN-protected) conversations and server PIN digest (`/api/hiddenconvers/get-all`).
    pub async fn get_hidden_conversations(&self) -> Result<HiddenConversationsResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/hiddenconvers/get-all");
        let params = serde_json::json!({
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_hidden_conversations(val)
    }

    /// Adds or removes conversations from the hidden-chats list (`/api/hiddenconvers/add-remove`).
    pub async fn update_hidden_conversations(
        &self,
        add: &[(String, bool)],
        del: &[(String, bool)],
    ) -> Result<StatusResponse> {
        if add.is_empty() && del.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "At least one conversation must be added or removed".into(),
            ));
        }
        let map_entries = |items: &[(String, bool)]| -> Vec<serde_json::Value> {
            items
                .iter()
                .map(|(id, is_group)| {
                    let clean_id = id.strip_prefix('g').unwrap_or(id).trim();
                    serde_json::json!({
                        "thread_id": clean_id,
                        "is_group": if *is_group { 1 } else { 0 },
                    })
                })
                .collect()
        };
        let add_json = serde_json::Value::Array(map_entries(add)).to_string();
        let del_json = serde_json::Value::Array(map_entries(del)).to_string();
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/hiddenconvers/add-remove");
        let body = serde_json::json!({
            "del_threads": del_json,
            "add_threads": add_json,
            "imei": self.imei(),
        });
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_status_response(val)
    }

    /// Updates the hidden-chat PIN using MD5 digest of `pin_plain` (`/api/hiddenconvers/update-pin`).
    pub async fn update_hidden_pin(&self, pin_plain: &str) -> Result<StatusResponse> {
        if pin_plain.is_empty() {
            return Err(ZaloError::InvalidArgument("PIN cannot be empty".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/hiddenconvers/update-pin");
        let params = serde_json::json!({
            "new_pin": crypto::md5_hex(pin_plain.as_bytes()),
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Resets the hidden-chat PIN (`/api/hiddenconvers/reset`).
    pub async fn reset_hidden_pin(&self) -> Result<StatusResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/hiddenconvers/reset");
        let val = self.get_plain_value(&url_str).await?;
        parse_status_response(val)
    }

    /// Lists conversations with auto-delete (disappearing messages) enabled (`/api/conv/autodelete/getConvers`).
    pub async fn get_auto_delete_conversations(&self) -> Result<Vec<AutoDeleteConv>> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/conv/autodelete/getConvers");
        let val = self
            .get_encrypted_value(&url_str, &serde_json::json!({}), &[])
            .await?;
        parse_lenient_vec(val, &["convers", "items", "data"])
    }

    /// Sets the disappearing-message TTL in milliseconds (`0` disables) for a conversation (`/api/conv/autodelete/updateConvers`).
    pub async fn update_auto_delete_conversation(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        ttl_ms: i64,
    ) -> Result<StatusResponse> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/conv/autodelete/updateConvers");
        let params = serde_json::json!({
            "threadId": clean_id,
            "isGroup": if thread_type == ThreadType::Group { 1 } else { 0 },
            "ttl": ttl_ms,
            "clientLang": self.language(),
        });
        let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let url = self
            .http
            .make_url(&url_str, &[("params", encrypted.as_str())], true)?;
        let resp = self.http.post_form(url, &[], None).await?;
        let val = self
            .http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await?;
        parse_status_response(val)
    }

    /// Lists archived conversations (`/api/archivedchat/list`).
    pub async fn get_archived_conversations(
        &self,
        version: i64,
    ) -> Result<ArchivedChatListResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().label, "label")?;
        let url_str = format!("{base}/api/archivedchat/list");
        let params = serde_json::json!({
            "version": version,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(ArchivedChatListResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Archives or unarchives conversations (`action_type`: `0` = archive, `1` = unarchive) (`/api/archivedchat/update`).
    pub async fn update_archived_conversations(
        &self,
        ids: &[ArchivedChatItem],
        version: i64,
        action_type: i32,
    ) -> Result<ArchivedChatListResponse> {
        if ids.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing conversation ids".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().label, "label")?;
        let url_str = format!("{base}/api/archivedchat/update");
        let body = serde_json::json!({
            "ids": ids,
            "version": version,
            "actionType": action_type,
            "imei": self.imei(),
        });
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(ArchivedChatListResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Lists personal To-Do tasks (`/api/board/personal/list`).
    pub async fn list_todos(
        &self,
        scroll_id: Option<&str>,
        queries: Option<&serde_json::Value>,
        offset: u32,
        limit: u32,
        todo_type: i32,
    ) -> Result<Vec<TodoItem>> {
        let base = ZpwServiceMap::pick(&self.service_map().boards, "boards")?;
        let url_str = format!("{base}/api/board/personal/list");
        let params = build_list_todos_params(scroll_id, queries, offset, limit, todo_type)?;
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_lenient_vec(val, &["tasks", "items", "todos", "data"])
    }

    /// Synchronizes personal To-Do tasks incrementally (`/api/board/personal/todo/verify`).
    pub async fn verify_todos(
        &self,
        scroll_id: &str,
        last_updated_time: i64,
    ) -> Result<TodoVerifyResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().boards, "boards")?;
        let url_str = format!("{base}/api/board/personal/todo/verify");
        let params = build_verify_todos_params(scroll_id, last_updated_time, self.imei());
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_single_struct(val, &["data"])
    }

    /// Creates a personal To-Do task (`/api/board/personal/todo/create`).
    pub async fn create_todo(&self, input: &CreateTodoInput) -> Result<TodoItem> {
        if input.content.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing content for create_todo".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().boards, "boards")?;
        let url_str = format!("{base}/api/board/personal/todo/create");
        let body = build_create_todo_body(input, self.imei())?;

        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_single_struct(val, &["task", "todo", "data"])
    }

    /// Updates an existing personal To-Do task (`/api/board/personal/todo/update`).
    pub async fn update_todo(&self, input: &UpdateTodoInput) -> Result<TodoItem> {
        if input.id.trim().is_empty() || input.content.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing id or content for update_todo".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().boards, "boards")?;
        let url_str = format!("{base}/api/board/personal/todo/update");
        let update_time = input
            .update_time
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let body = build_update_todo_body(input, self.uid(), update_time)?;
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_single_struct(val, &["task", "todo", "data"])
    }

    /// Fetches a single personal To-Do task by ID (`/api/board/personal/get`).
    pub async fn get_todo_detail(&self, todo_id: &str) -> Result<TodoItem> {
        let clean_id = clean_non_empty_id(todo_id, "todo_id")?;
        let base = ZpwServiceMap::pick(&self.service_map().boards, "boards")?;
        let url_str = format!("{base}/api/board/personal/get");
        let params = serde_json::json!({
            "id": clean_id,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_single_struct(val, &["task", "todo", "data"])
    }

    async fn send_todo_task_ids_get(
        &self,
        path: &str,
        task_ids: &[&str],
        op_name: &str,
    ) -> Result<StatusResponse> {
        let cleaned: Vec<&str> = task_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        if cleaned.is_empty() {
            return Err(ZaloError::InvalidArgument(format!(
                "Missing task_ids for {op_name}"
            )));
        }
        let base = ZpwServiceMap::pick(&self.service_map().boards, "boards")?;
        let url_str = format!("{base}{path}");
        let params = serde_json::json!({
            "taskIds": cleaned,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Sends a reminder notification ("ding") for one or more personal To-Do tasks (`/api/board/personal/todo/ding`).
    pub async fn ding_todo(&self, task_ids: &[&str]) -> Result<StatusResponse> {
        self.send_todo_task_ids_get("/api/board/personal/todo/ding", task_ids, "ding_todo")
            .await
    }

    /// Acknowledges a To-Do reminder "ding" for one or more task IDs (`/api/board/personal/todo/dingack`).
    pub async fn ack_todo_ding(&self, task_ids: &[&str]) -> Result<StatusResponse> {
        self.send_todo_task_ids_get(
            "/api/board/personal/todo/dingack",
            task_ids,
            "ack_todo_ding",
        )
        .await
    }

    /// Updates a personal To-Do task's completion status (`/api/board/personal/todo/status`).
    pub async fn update_todo_status(&self, todo_id: &str, status: i32) -> Result<StatusResponse> {
        if todo_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing todo_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().boards, "boards")?;
        let url_str = format!("{base}/api/board/personal/todo/status");
        let params = serde_json::json!({
            "id": todo_id.trim(),
            "status": status,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Deletes a personal To-Do task (`/api/board/personal/delete`).
    pub async fn delete_todo(&self, todo_id: &str) -> Result<StatusResponse> {
        if todo_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing todo_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().boards, "boards")?;
        let url_str = format!("{base}/api/board/personal/delete");
        let params = serde_json::json!({
            "id": todo_id.trim(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Fetches synced recent search conversations and keywords (`/api/recentsearch/list`).
    pub async fn get_recent_searches(&self, version: i64) -> Result<RecentSearchListResponse> {
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().recent_search, "recent_search")?;
        let url_str = format!("{base}/api/recentsearch/list");
        let params = serde_json::json!({
            "version": version,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(RecentSearchListResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Syncs updated recent search conversations and keywords (`/api/recentsearch/update`).
    pub async fn update_recent_searches(
        &self,
        list_recent: &[RecentSearchItem],
        list_keyword: &[RecentKeywordItem],
        version: i64,
    ) -> Result<RecentSearchListResponse> {
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().recent_search, "recent_search")?;
        let url_str = format!("{base}/api/recentsearch/update");
        let body = build_update_recent_searches_params(
            list_recent,
            list_keyword,
            version,
            self.imei(),
        );
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(RecentSearchListResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Lists conversations with forwarding/sharing blocked (`/api/conv/blocksharing/getConvers`).
    pub async fn get_block_sharing_convers(&self) -> Result<Vec<BlockSharingConvItem>> {
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/conv/blocksharing/getConvers");
        let val = self
            .get_encrypted_value(&url_str, &serde_json::json!({}), &[])
            .await?;
        parse_lenient_vec(val, &["convers", "items", "data"])
    }

    /// Enables or disables sharing/forwarding restriction for a conversation (`/api/conv/blocksharing/updateConvers`).
    pub async fn set_block_sharing(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        enabled: bool,
    ) -> Result<StatusResponse> {
        let clean_id = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().conversation, "conversation")?;
        let url_str = format!("{base}/api/conv/blocksharing/updateConvers");
        let body = build_set_block_sharing_params(
            clean_id,
            thread_type,
            enabled,
            self.effective_lang(),
        );
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_status_response(val)
    }

    /// Lists auto-reply rules (`/api/autoreply/list`).
    pub async fn list_auto_replies(&self) -> Result<Vec<AutoReplyItem>> {
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().auto_reply, "auto_reply")?;
        let url_str = format!("{base}/api/autoreply/list");
        let params = serde_json::json!({
            "version": 0,
            "cliLang": self.effective_lang(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_lenient_vec(val, &["item", "items", "rules", "data"])
    }

    /// Creates a new auto-reply rule (`POST /api/autoreply/create` with query-encoded `params` and empty body).
    pub async fn create_auto_reply(&self, item: &AutoReplyItem) -> Result<AutoReplyItem> {
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().auto_reply, "auto_reply")?;
        let url_str = format!("{base}/api/autoreply/create");
        let params = build_auto_reply_create_params(item, self.effective_lang());
        let val = self
            .post_encrypted_query_value(&url_str, &params, &[])
            .await?;
        parse_created_auto_reply(val, item)
    }

    /// Updates an existing auto-reply rule (`POST /api/autoreply/update` with query-encoded `params` and empty body).
    pub async fn update_auto_reply(&self, item: &AutoReplyItem) -> Result<StatusResponse> {
        if item.id <= 0 {
            return Err(ZaloError::InvalidArgument(
                "Missing positive auto-reply rule id".into(),
            ));
        }
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().auto_reply, "auto_reply")?;
        let url_str = format!("{base}/api/autoreply/update");
        let params = build_auto_reply_update_params(item, self.effective_lang());
        let val = self
            .post_encrypted_query_value(&url_str, &params, &[])
            .await?;
        parse_status_response(val)
    }

    /// Deletes an auto-reply rule by ID (`POST /api/autoreply/delete` with query-encoded `params` and empty body).
    pub async fn delete_auto_reply(&self, id: i64) -> Result<StatusResponse> {
        if id <= 0 {
            return Err(ZaloError::InvalidArgument(
                "Missing positive auto-reply rule id".into(),
            ));
        }
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().auto_reply, "auto_reply")?;
        let url_str = format!("{base}/api/autoreply/delete");
        let params = build_auto_reply_delete_params(id, self.effective_lang());
        let val = self
            .post_encrypted_query_value(&url_str, &params, &[])
            .await?;
        parse_status_response(val)
    }

    /// Deletes a user or group conversation for the current user (`onlyMe = 1`).
    pub async fn delete_conversation(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        last_cli_msg_id: &str,
        last_global_msg_id: &str,
        owner_id: &str,
    ) -> Result<StatusResponse> {
        if thread_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        let now_ms = Utc::now().timestamp_millis();
        let (url_str, target_key) = match thread_type {
            ThreadType::User => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                (format!("{base}/api/message/deleteconver"), "toid")
            }
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                (format!("{base}/api/group/deleteconver"), "grid")
            }
        };
        let params = serde_json::json!({
            target_key: thread_id,
            "cliMsgId": now_ms.to_string(),
            "conver": {
                "ownerId": owner_id,
                "cliMsgId": last_cli_msg_id,
                "globalMsgId": last_global_msg_id,
            },
            "onlyMe": 1,
            "imei": self.imei(),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Shares a group poll to the conversation (`/api/poll/share`).
    pub async fn share_poll(&self, poll_id: i64) -> Result<StatusResponse> {
        if poll_id <= 0 {
            return Err(ZaloError::InvalidArgument("Invalid poll_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_poll, "group_poll")?;
        let url_str = format!("{base}/api/poll/share");
        let params = build_share_poll_params(poll_id, self.imei());
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Checks whether a failed WebSocket connection may fall back to long-polling (`/api/flp/sn`).
    pub async fn request_fallback_lp(
        &self,
        endpoint: &str,
        last_socket_connected: i64,
    ) -> Result<FallbackLpResponse> {
        let clean_endpoint = endpoint.trim();
        if clean_endpoint.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing endpoint".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().fallback_lp, "fallback_lp")?;
        let url_str = format!("{base}/api/flp/sn");
        let trigger_time = Local::now().format("%m/%d/%Y, %I:%M:%S %p").to_string();
        let params = build_fallback_lp_params(clean_endpoint, last_socket_connected, &trigger_time);
        match self.get_encrypted_value(&url_str, &params, &[]).await {
            Ok(data) => Ok(FallbackLpResponse {
                allowed: true,
                error_code: 0,
                error_message: String::new(),
                data,
            }),
            Err(ZaloError::Api {
                code: Some(721),
                message,
            }) => Ok(FallbackLpResponse {
                allowed: false,
                error_code: 721,
                error_message: message,
                data: serde_json::Value::Null,
            }),
            Err(err) => Err(err),
        }
    }

    /// Polls an HTTP long-poll fallback endpoint (`zpw_chts_new` / `zpw_ctrs_new`) with raw `params`.
    pub async fn poll_long_poll_endpoint(
        &self,
        domain: &str,
        last_action_params: &str,
        timeout_secs: u64,
    ) -> Result<serde_json::Value> {
        let trimmed = domain.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing long-poll domain".into(),
            ));
        }
        let mut url = self.http.make_url(&format!("{trimmed}/"), &[], true)?;
        let ts_str = Utc::now().timestamp().to_string();
        url.query_pairs_mut()
            .append_pair("params", last_action_params)
            .append_pair("ts", &ts_str);
        let resp = self
            .http
            .get_with_timeout(
                url,
                None,
                std::time::Duration::from_secs(timeout_secs.max(1)),
            )
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(ZaloError::api(
                Some(i64::from(status.as_u16())),
                format!("HTTP request failed with status {status}: {text}"),
            ));
        }
        decode_long_poll_response(&text, self.secret_key())
    }

    /// Requests historical message pull from the user's mobile device (`/api/message/pull_mobile_msg`).
    pub async fn pull_mobile_msg(
        &self,
        pc_name: &str,
        public_key: &str,
        from_seq_id: i64,
        min_seq_id: i64,
        is_retry: bool,
        temp_key: &str,
    ) -> Result<StatusResponse> {
        let clean_pc = pc_name.trim();
        let clean_pk = public_key.trim();
        if clean_pc.is_empty() || clean_pk.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "pc_name and public_key cannot be empty for pull_mobile_msg".into(),
            ));
        }
        let effective_from_seq_id = if from_seq_id > 0 {
            from_seq_id.saturating_add(1)
        } else {
            from_seq_id
        };
        let is_retry_int = i32::from(is_retry);
        let base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = format!("{base}/api/message/pull_mobile_msg");
        let params = serde_json::json!({
            "pc_name": clean_pc,
            "public_key": clean_pk,
            "from_seq_id": effective_from_seq_id,
            "is_retry": is_retry_int,
            "min_seq_id": min_seq_id,
            "temp_key": temp_key,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Requests Sync v2 conversation or message history over HTTP fallback (`/api/transfer-sync-v2/request-sync`).
    pub async fn request_sync_v2_http(
        &self,
        req_id: &str,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let clean_req_id = req_id.trim();
        if clean_req_id.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "req_id cannot be empty for request_sync_v2_http".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = format!("{base}/api/transfer-sync-v2/request-sync");
        let data_json = serde_json::to_string(payload)?;
        let params = serde_json::json!({
            "reqId": clean_req_id,
            "data": data_json,
        });
        self.get_encrypted_value(&url_str, &params, &[]).await
    }

    /// Downloads a Sync v2 encrypted batch payload from `batch_url`, enforcing `max_bytes`.
    pub async fn download_sync2_batch_bytes(
        &self,
        batch_url: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let parsed = url::Url::parse(batch_url.trim())
            .map_err(|e| ZaloError::InvalidArgument(format!("invalid sync2 batch URL: {e}")))?;
        if !matches!(parsed.scheme(), "https" | "http") {
            return Err(ZaloError::InvalidArgument(format!(
                "unsupported sync2 batch URL scheme: {}",
                parsed.scheme()
            )));
        }
        let mut last_err = None;
        for attempt in 1..=3 {
            let resp = match self
                .http()
                .get_with_timeout(parsed.clone(), None, std::time::Duration::from_secs(60))
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    last_err = Some(err);
                    if attempt < 3 {
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        continue;
                    }
                    break;
                }
            };
            let status = resp.status();
            if !status.is_success() {
                let err = ZaloError::Crypto(format!(
                    "sync2 batch download failed with HTTP {status}"
                ));
                if attempt < 3 && (status.as_u16() == 429 || status.is_server_error()) {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    continue;
                }
                return Err(err);
            }
            if let Some(len) = resp.content_length()
                && len > max_bytes as u64
            {
                return Err(ZaloError::Crypto(format!(
                    "sync2 batch size {len} exceeds limit {max_bytes}"
                )));
            }
            let bytes = match resp.bytes().await {
                Ok(bytes) => bytes,
                Err(err) => {
                    last_err = Some(ZaloError::from(err));
                    if attempt < 3 {
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        continue;
                    }
                    break;
                }
            };
            if bytes.len() > max_bytes {
                return Err(ZaloError::Crypto(format!(
                    "sync2 batch payload {} exceeds limit {max_bytes}",
                    bytes.len()
                )));
            }
            return Ok(bytes.to_vec());
        }
        Err(last_err.unwrap_or_else(|| {
            ZaloError::Crypto("sync2 batch download failed after retries".into())
        }))
    }

    /// Cancels an active mobile message pull session (`/api/message/cancel_pull_mobile_msg`).
    pub async fn cancel_pull_mobile_msg(
        &self,
        pc_name: &str,
        public_key: &str,
    ) -> Result<StatusResponse> {
        let clean_pc = pc_name.trim();
        let clean_pk = public_key.trim();
        if clean_pc.is_empty() || clean_pk.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "pc_name and public_key cannot be empty for cancel_pull_mobile_msg".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = format!("{base}/api/message/cancel_pull_mobile_msg");
        let params = serde_json::json!({
            "pc_name": clean_pc,
            "public_key": clean_pk,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }
}

fn check_lp_error_code(val: &serde_json::Value) -> Result<()> {
    if let Some(code) = val.get("error_code").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    }) && code != 0
    {
        let msg = val
            .get("error_message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        return Err(ZaloError::api(Some(code), msg));
    }
    Ok(())
}

fn normalize_lp_empty_data(val: serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::String(ref s) if s.trim().is_empty() => serde_json::Value::Null,
        other => other,
    }
}

fn is_direct_lp_payload(val: &serde_json::Value) -> bool {
    val.get("msgs").is_some() || val.get("lastActionId").is_some()
}

fn decode_long_poll_response(text: &str, secret_key: &str) -> Result<serde_json::Value> {
    if text.trim().is_empty() {
        return Ok(serde_json::Value::Null);
    }
    let outer: serde_json::Value = serde_json::from_str(text)?;
    check_lp_error_code(&outer)?;

    let Some(data_field) = outer.get("data") else {
        return Ok(outer);
    };

    if let Some(encoded) = data_field.as_str() {
        let trimmed = encoded.trim();
        if trimmed.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        let decoded_val = if let Some(enc_mode) = outer
            .get("encrypt")
            .and_then(|v| v.as_u64())
            .and_then(|m| u8::try_from(m).ok())
            .filter(|m| *m <= 3)
        {
            crypto::decode_event_data(enc_mode, trimmed, Some(secret_key))?
        } else {
            match crypto::decode_aes(secret_key, trimmed) {
                Ok(plain) => serde_json::from_str(&plain)?,
                Err(err) => {
                    if trimmed.starts_with('{') || trimmed.starts_with('[') {
                        serde_json::from_str(trimmed)?
                    } else {
                        return Err(err);
                    }
                }
            }
        };
        check_lp_error_code(&decoded_val)?;
        if !is_direct_lp_payload(&decoded_val)
            && let Some(inner_data) = decoded_val.get("data")
        {
            return Ok(normalize_lp_empty_data(inner_data.clone()));
        }
        return Ok(decoded_val);
    }

    if is_direct_lp_payload(&outer) {
        return Ok(outer);
    }
    Ok(normalize_lp_empty_data(data_field.clone()))
}

fn build_fallback_lp_params(
    endpoint: &str,
    last_socket_connected: i64,
    trigger_time: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": 4,
        "trigger_time": trigger_time,
        "time_to_finish": 0,
        "direct_error": serde_json::Value::Null,
        "session_errors": [],
        "last_socket_connected": last_socket_connected,
        "endpoint": endpoint,
    })
}

fn build_share_poll_params(poll_id: i64, imei: &str) -> serde_json::Value {
    serde_json::json!({
        "poll_id": poll_id,
        "imei": imei,
    })
}

fn seconds_until_next_8am() -> i64 {
    let now = Local::now();
    let mut target = now
        .date_naive()
        .and_hms_opt(8, 0, 0)
        .expect("08:00:00 is valid");
    if now.hour() >= 8 {
        target += ChronoDuration::days(1);
    }
    let delta = target.signed_duration_since(now.naive_local());
    delta.num_seconds().max(0)
}

fn parse_status_response(val: serde_json::Value) -> Result<StatusResponse> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(StatusResponse::default());
    };
    Ok(serde_json::from_value(parsed)?)
}

fn normalize_board_pin_params(params: &serde_json::Value) -> serde_json::Value {
    let normalize_obj = |map: &serde_json::Map<String, serde_json::Value>| -> serde_json::Map<String, serde_json::Value> {
        let mut obj = map.clone();
        obj.remove("needPin");
        let global_id = obj
            .get("globalMsgId")
            .or_else(|| obj.get("global_msg_id"))
            .or_else(|| obj.get("msgId"))
            .filter(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
            .cloned();
        if let Some(gid) = global_id {
            obj.entry("msgId").or_insert_with(|| gid.clone());
            obj.entry("globalMsgId").or_insert_with(|| gid.clone());
            obj.entry("global_msg_id").or_insert(gid);
        }
        let cli_id = obj
            .get("cliMsgId")
            .or_else(|| obj.get("client_msg_id"))
            .filter(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
            .cloned();
        if let Some(cid) = cli_id {
            obj.entry("cliMsgId").or_insert_with(|| cid.clone());
            obj.entry("client_msg_id").or_insert(cid);
        }
        obj
    };
    match params {
        serde_json::Value::Object(map) => serde_json::Value::Object(normalize_obj(map)),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if let Ok(serde_json::Value::Object(map)) =
                serde_json::from_str::<serde_json::Value>(trimmed)
            {
                serde_json::Value::String(
                    serde_json::Value::Object(normalize_obj(&map)).to_string(),
                )
            } else {
                params.clone()
            }
        }
        other => other.clone(),
    }
}

fn parse_unread_mark_response(val: serde_json::Value) -> Result<GetUnreadMarkResponse> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(GetUnreadMarkResponse::default());
    };
    let status = parsed.get("status").and_then(value_as_i32).unwrap_or(0);
    let raw_data = parsed
        .get("data")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let data: UnreadMarkData = match parse_value_if_json_str(raw_data)? {
        None => UnreadMarkData::default(),
        Some(v) => serde_json::from_value(v)?,
    };
    Ok(GetUnreadMarkResponse { data, status })
}

fn parse_unread_update_response(val: serde_json::Value) -> Result<UnreadMarkUpdateResponse> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(UnreadMarkUpdateResponse::default());
    };
    let status = parsed.get("status").and_then(value_as_i32).unwrap_or(0);
    let raw_data = parsed
        .get("data")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let data: UnreadMarkUpdateData = match parse_value_if_json_str(raw_data)? {
        None => UnreadMarkUpdateData::default(),
        Some(v) => serde_json::from_value(v)?,
    };
    Ok(UnreadMarkUpdateResponse { data, status })
}

fn value_as_i32(val: &serde_json::Value) -> Option<i32> {
    match val {
        serde_json::Value::Number(n) => n.as_i64().and_then(|v| i32::try_from(v).ok()),
        serde_json::Value::String(s) => s.trim().parse::<i32>().ok(),
        _ => None,
    }
}

fn parse_value_if_json_str(mut val: serde_json::Value) -> Result<Option<serde_json::Value>> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
            return Ok(None);
        }
        val = serde_json::from_str(trimmed)?;
    }
    if val.is_null() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

fn unwrap_nested_data(val: serde_json::Value) -> Result<Option<serde_json::Value>> {
    let Some(mut parsed) = parse_value_if_json_str(val)? else {
        return Ok(None);
    };
    if let Some(inner) = parsed.get("data").cloned()
        && let Some(unwrapped) = parse_value_if_json_str(inner)?
    {
        parsed = unwrapped;
    }
    Ok(Some(parsed))
}

fn parse_lenient_vec<T: serde::de::DeserializeOwned>(
    val: serde_json::Value,
    keys: &[&str],
) -> Result<Vec<T>> {
    let Some(parsed) = unwrap_nested_data(val)? else {
        return Ok(Vec::new());
    };
    let arr_opt = parsed.as_array().or_else(|| {
        keys.iter()
            .find_map(|k| parsed.get(*k).and_then(|v| v.as_array()))
    });
    let Some(arr) = arr_opt else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if item.is_null() {
            continue;
        }
        match serde_json::from_value::<T>(item.clone()) {
            Ok(parsed_item) => out.push(parsed_item),
            Err(err) => {
                tracing::warn!(error = %err, "Skipping malformed list entry");
            }
        }
    }
    Ok(out)
}

fn parse_single_struct<T: serde::de::DeserializeOwned + Default>(
    val: serde_json::Value,
    keys: &[&str],
) -> Result<T> {
    let Some(parsed) = unwrap_nested_data(val)? else {
        return Ok(T::default());
    };
    for k in keys {
        if let Some(inner) = parsed.get(*k)
            && inner.is_object()
        {
            return Ok(serde_json::from_value(inner.clone())?);
        }
    }
    Ok(serde_json::from_value(parsed)?)
}

fn parse_preload_last_messages(
    self_uid: &str,
    val: &serde_json::Value,
) -> PreloadLastMessagesResponse {
    let owned_inner = val.get("data").and_then(|v| match v {
        serde_json::Value::Object(_) => Some(v.clone()),
        serde_json::Value::String(s) if !s.trim().is_empty() => {
            serde_json::from_str::<serde_json::Value>(s).ok()
        }
        _ => None,
    });
    let src = owned_inner.as_ref().unwrap_or(val);

    let clear_unreads = src
        .get("clearUnreads")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| match serde_json::from_value::<ClearUnreadEntry>(item.clone()) {
                    Ok(entry) => Some(entry),
                    Err(err) => {
                        tracing::warn!(error = %err, "Skipping malformed clearUnreads entry");
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let (user_msgs, u_undos, u_deletes) = parse_preload_msg_list(self_uid, src, "msgs", ThreadType::User);
    let (group_msgs, g_undos, g_deletes) =
        parse_preload_msg_list(self_uid, src, "groupMsgs", ThreadType::Group);
    let (page_msgs, p_undos, p_deletes) =
        parse_preload_msg_list(self_uid, src, "pageMsgs", ThreadType::User);

    let mut undos = u_undos;
    undos.extend(g_undos);
    undos.extend(p_undos);

    let mut deletes = u_deletes;
    deletes.extend(g_deletes);
    deletes.extend(p_deletes);

    PreloadLastMessagesResponse {
        user_msgs,
        group_msgs,
        page_msgs,
        undos,
        deletes,
        clear_unreads,
    }
}

fn parse_media_store_items(arr: &[serde_json::Value]) -> Vec<MediaStoreItem> {
    let mut items = Vec::with_capacity(arr.len());
    for item in arr {
        if item.is_null() {
            continue;
        }
        match serde_json::from_value::<MediaStoreItem>(item.clone()) {
            Ok(parsed_item) => items.push(parsed_item),
            Err(err) => {
                tracing::warn!(error = %err, "Skipping malformed MediaStoreItem entry");
            }
        }
    }
    items
}

fn parse_media_store_preview(val: serde_json::Value) -> Result<MediaStorePreviewResponse> {
    #[derive(Default, serde::Deserialize)]
    struct HasMoreWrapper {
        #[serde(
            rename = "hasMore",
            alias = "has_more",
            default,
            deserialize_with = "de_bool_from_any"
        )]
        has_more: bool,
    }

    let Some(parsed) = unwrap_nested_data(val)? else {
        return Ok(MediaStorePreviewResponse::default());
    };
    if let Some(arr) = parsed.as_array() {
        return Ok(MediaStorePreviewResponse {
            items: parse_media_store_items(arr),
            has_more: false,
        });
    }
    let items = parsed
        .get("items")
        .and_then(|v| v.as_array())
        .map(|arr| parse_media_store_items(arr))
        .unwrap_or_default();
    let has_more = serde_json::from_value::<HasMoreWrapper>(parsed)
        .map(|w| w.has_more)
        .unwrap_or(false);
    Ok(MediaStorePreviewResponse { items, has_more })
}

fn normalize_media_store_type(media_type: &str) -> &str {
    let trimmed = media_type.trim();
    if trimmed.eq_ignore_ascii_case("photo") {
        "media"
    } else {
        trimmed
    }
}

fn build_remove_media_store_params(
    base: &str,
    clean_id: &str,
    use_cloud: bool,
    media_type: &str,
    media_id: &str,
) -> (String, serde_json::Value) {
    if use_cloud {
        (
            format!("{base}/api/media/oneone/remove"),
            serde_json::json!({
                "media_type": media_type,
                "media_id": media_id,
            }),
        )
    } else {
        (
            format!("{base}/api/mediastore/remove"),
            serde_json::json!({
                "media_type": media_type,
                "media_id": media_id,
                "group_id": clean_id,
            }),
        )
    }
}

fn build_last_seen_batch_params(group_ids: &[&str], user_ids: &[&str]) -> serde_json::Value {
    let inner = serde_json::json!({
        "group": group_ids,
        "oneone": user_ids,
    });
    serde_json::json!({
        "param": inner.to_string(),
    })
}

fn parse_reminder_responses(val: serde_json::Value) -> Result<ReminderResponses> {
    let Some(parsed) = unwrap_nested_data(val)? else {
        return Ok(ReminderResponses::default());
    };
    let accept_members = extract_member_uid_list(
        &parsed,
        &["acceptMember", "accept_member", "accept", "acceptMembers"],
    );
    let reject_members = extract_member_uid_list(
        &parsed,
        &["rejectMember", "reject_member", "reject", "rejectMembers"],
    );
    Ok(ReminderResponses {
        accept_members,
        reject_members,
    })
}

fn extract_member_uid_list(obj: &serde_json::Value, keys: &[&str]) -> Vec<String> {
    let raw_val = keys.iter().find_map(|k| obj.get(*k));
    let parsed_arr;
    let items = match raw_val {
        Some(serde_json::Value::Array(arr)) => arr.as_slice(),
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
            let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(s.trim())
            else {
                return Vec::new();
            };
            parsed_arr = arr;
            parsed_arr.as_slice()
        }
        _ => return Vec::new(),
    };
    items
        .iter()
        .filter_map(extract_member_uid)
        .collect()
}

fn extract_member_uid(item: &serde_json::Value) -> Option<String> {
    match item {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Object(map) => ["uid", "userId", "user_id", "id"]
            .iter()
            .find_map(|k| match map.get(*k) {
                Some(serde_json::Value::String(s)) => {
                    let trimmed = s.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                }
                Some(serde_json::Value::Number(n)) => Some(n.to_string()),
                _ => None,
            }),
        _ => None,
    }
}

fn build_friendboard_create_params(
    clean_id: &str,
    uid: &str,
    options: &PinBoardTopicOptions,
    normalized_params: &serde_json::Value,
    lang: &str,
) -> serde_json::Value {
    let params_str = match normalized_params {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let mut topic = serde_json::Map::new();
    if let Some(tid) = options.topic_id.as_deref().filter(|s| !s.trim().is_empty()) {
        let trimmed = tid.trim();
        topic.insert("id".into(), serde_json::json!(trimmed));
        topic.insert("topicId".into(), serde_json::json!(trimmed));
    }
    topic.insert("type".into(), serde_json::json!(options.topic_type));
    topic.insert(
        "color".into(),
        serde_json::json!(options.color.unwrap_or(-16_777_216)),
    );
    topic.insert(
        "emoji".into(),
        serde_json::json!(options.emoji.as_deref().unwrap_or("")),
    );
    topic.insert(
        "startTime".into(),
        serde_json::json!(options.start_time.unwrap_or(-1)),
    );
    topic.insert(
        "duration".into(),
        serde_json::json!(options.duration.unwrap_or(-1)),
    );
    topic.insert("params".into(), serde_json::json!(params_str));
    topic.insert("repeat".into(), serde_json::json!(options.repeat.unwrap_or(0)));
    topic.insert("creatorId".into(), serde_json::json!(uid));
    serde_json::json!({
        "conversationId": clean_id,
        "topic": serde_json::Value::Object(topic),
        "version": 0,
        "lang": lang,
    })
}

fn build_list_board_items_params(
    clean_gid: &str,
    board_type: i32,
    page: u32,
    count: u32,
    last_id: &str,
    last_type: i32,
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "group_id": clean_gid,
        "board_type": board_type,
        "page": page,
        "count": count,
        "last_id": last_id,
        "last_type": last_type,
        "imei": imei,
    })
}

fn build_list_reminders_params(
    clean_id: &str,
    thread_type: ThreadType,
    page: u32,
    count: u32,
    imei: &str,
) -> (&'static str, serde_json::Value) {
    match thread_type {
        ThreadType::Group => {
            let object_data = serde_json::json!({
                "group_id": clean_id,
                "board_type": 1,
                "page": page,
                "count": count,
                "last_id": 0,
                "last_type": 0,
            });
            (
                "/api/board/listReminder",
                serde_json::json!({
                    "objectData": object_data.to_string(),
                    "imei": imei,
                }),
            )
        }
        ThreadType::User => {
            let object_data = serde_json::json!({
                "uid": clean_id,
                "board_type": 1,
                "page": page,
                "count": count,
                "last_id": 0,
                "last_type": 0,
            });
            (
                "/api/board/oneone/list",
                serde_json::json!({
                    "objectData": object_data.to_string(),
                }),
            )
        }
    }
}

fn build_update_board_note_params(
    clean_gid: &str,
    topic_id: &str,
    title: &str,
    pin: bool,
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "grid": clean_gid,
        "topicId": topic_id,
        "type": 0,
        "color": -16_777_216,
        "emoji": "",
        "startTime": -1,
        "duration": -1,
        "params": serde_json::json!({ "title": title }).to_string(),
        "pinAct": if pin { 1 } else { 2 },
        "repeat": 0,
        "imei": imei,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_create_reminder_params(
    clean_id: &str,
    thread_type: ThreadType,
    title: &str,
    start_time: i64,
    repeat: i32,
    emoji: &str,
    pin: bool,
    uid: &str,
    imei: &str,
) -> (&'static str, serde_json::Value) {
    match thread_type {
        ThreadType::Group => (
            "/api/board/topic/createv2",
            serde_json::json!({
                "grid": clean_id,
                "type": 0,
                "color": -16_777_216,
                "emoji": emoji,
                "startTime": start_time,
                "duration": -1,
                "params": serde_json::json!({ "title": title }).to_string(),
                "repeat": repeat,
                "pinAct": if pin { 1 } else { 0 },
                "imei": imei,
            }),
        ),
        ThreadType::User => {
            let object_data = serde_json::json!({
                "toUid": clean_id,
                "type": 0,
                "color": -16_777_216,
                "emoji": emoji,
                "startTime": start_time,
                "duration": -1,
                "params": { "title": title },
                "needPin": pin,
                "repeat": repeat,
                "creatorUid": uid,
                "src": 0,
            });
            (
                "/api/board/oneone/create",
                serde_json::json!({
                    "objectData": object_data.to_string(),
                    "imei": imei,
                }),
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_update_reminder_params(
    clean_id: &str,
    thread_type: ThreadType,
    topic_id: &str,
    title: &str,
    start_time: i64,
    repeat: i32,
    emoji: &str,
    pin: bool,
    creator_uid: &str,
    imei: &str,
) -> (&'static str, serde_json::Value) {
    match thread_type {
        ThreadType::Group => (
            "/api/board/topic/updatev2",
            serde_json::json!({
                "grid": clean_id,
                "topicId": topic_id,
                "type": 0,
                "color": -16_777_216,
                "emoji": emoji,
                "startTime": start_time,
                "duration": -1,
                "params": serde_json::json!({ "title": title }).to_string(),
                "pinAct": if pin { 1 } else { 2 },
                "repeat": repeat,
                "imei": imei,
            }),
        ),
        ThreadType::User => {
            let object_data = serde_json::json!({
                "creatorUid": creator_uid,
                "toUid": clean_id,
                "type": 0,
                "color": -16_777_216,
                "emoji": emoji,
                "startTime": start_time,
                "duration": -1,
                "params": { "title": title },
                "needPin": false,
                "reminderId": topic_id,
                "repeat": repeat,
            });
            (
                "/api/board/oneone/update",
                serde_json::json!({
                    "objectData": object_data.to_string(),
                }),
            )
        }
    }
}

fn build_list_todos_params(
    scroll_id: Option<&str>,
    queries: Option<&serde_json::Value>,
    offset: u32,
    limit: u32,
    todo_type: i32,
) -> Result<serde_json::Value> {
    let queries_str = match queries {
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(q) if !q.is_null() => serde_json::to_string(q)?,
        _ => serde_json::json!({ "role": "all" }).to_string(),
    };
    Ok(serde_json::json!({
        "scrollId": scroll_id.unwrap_or(""),
        "offset": offset,
        "limit": limit,
        "queries": queries_str,
        "type": todo_type,
    }))
}

fn build_verify_todos_params(
    scroll_id: &str,
    last_updated_time: i64,
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "scrollId": scroll_id,
        "lastUpdatedTime": last_updated_time,
        "imei": imei,
    })
}

fn build_create_todo_body(input: &CreateTodoInput, imei: &str) -> Result<serde_json::Value> {
    let mut body = serde_json::Map::new();
    body.insert("content".into(), serde_json::json!(input.content));
    body.insert("description".into(), serde_json::json!(input.description));
    body.insert(
        "assignees".into(),
        serde_json::json!(serde_json::to_string(&input.assignees)?),
    );
    let watchers_val = if input.watchers.is_empty() {
        String::new()
    } else {
        serde_json::to_string(&input.watchers)?
    };
    body.insert("watchers".into(), serde_json::json!(watchers_val));
    if let Some(due_date) = input.due_date {
        body.insert("dueDate".into(), serde_json::json!(due_date));
    }
    if let Some(ddt) = input.date_default_type {
        body.insert("dateDefaultType".into(), serde_json::json!(ddt));
    }
    if let Some(status) = input.status {
        body.insert("status".into(), serde_json::json!(status));
    }
    let extra_str = input
        .extra
        .as_ref()
        .map(|v| match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| "{}".to_string());
    body.insert("extra".into(), serde_json::json!(extra_str));
    if let Some(schedule) = &input.schedule {
        body.insert("schedule".into(), schedule.clone());
    }
    body.insert("src".into(), serde_json::json!(-1));
    body.insert("imei".into(), serde_json::json!(imei));
    Ok(serde_json::Value::Object(body))
}

fn build_update_todo_body(
    input: &UpdateTodoInput,
    self_uid: &str,
    update_time: i64,
) -> Result<serde_json::Value> {
    let creator = if input.creator.trim().is_empty() {
        self_uid
    } else {
        input.creator.trim()
    };
    let watchers_val = if input.watchers.is_empty() {
        String::new()
    } else {
        serde_json::to_string(&input.watchers)?
    };
    let extra_str = input
        .extra
        .as_ref()
        .map(|v| match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| "{}".to_string());
    Ok(serde_json::json!({
        "id": input.id.trim(),
        "assignees": serde_json::to_string(&input.assignees)?,
        "content": input.content,
        "creator": creator,
        "dateDefaultType": input.date_default_type,
        "description": input.description,
        "dueDate": input.due_date,
        "extra": extra_str,
        "watchers": watchers_val,
        "status": input.status,
        "updateTime": update_time,
        "schedule": input.schedule.clone().unwrap_or(serde_json::Value::Null),
    }))
}

fn parse_hidden_conversations(val: serde_json::Value) -> Result<HiddenConversationsResponse> {
    let Some(parsed) = unwrap_nested_data(val)? else {
        return Ok(HiddenConversationsResponse::default());
    };
    if parsed.is_array() {
        return Ok(serde_json::from_value(serde_json::json!({
            "pin": "",
            "threads": parsed,
        }))?);
    }
    Ok(serde_json::from_value(parsed)?)
}

fn parse_board_entries<T: serde::de::DeserializeOwned>(
    val: serde_json::Value,
    keys: &[&str],
) -> Result<Vec<T>> {
    let Some(parsed) = unwrap_nested_data(val)? else {
        return Ok(Vec::new());
    };
    let arr_owned: Option<Vec<serde_json::Value>> = if let Some(arr) = parsed.as_array() {
        Some(arr.clone())
    } else {
        keys.iter().find_map(|k| {
            let v = parsed.get(*k)?;
            match v {
                serde_json::Value::Array(arr) => Some(arr.clone()),
                serde_json::Value::String(s) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        serde_json::from_str::<Vec<serde_json::Value>>(trimmed).ok()
                    }
                }
                _ => None,
            }
        })
    };
    let Some(arr) = arr_owned else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if item.is_null() {
            continue;
        }
        let item_parsed;
        let item_ref = if let Some(s) = item.as_str() {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<serde_json::Value>(trimmed) {
                Ok(v) => {
                    item_parsed = v;
                    &item_parsed
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Skipping malformed stringified board entry");
                    continue;
                }
            }
        } else {
            &item
        };
        let target_parsed;
        let target = match item_ref.get("data") {
            Some(v @ serde_json::Value::Object(_)) => v,
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                match serde_json::from_str::<serde_json::Value>(s.trim()) {
                    Ok(v) => {
                        target_parsed = v;
                        &target_parsed
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "Skipping malformed stringified board entry data");
                        continue;
                    }
                }
            }
            _ => item_ref,
        };
        match serde_json::from_value::<T>(target.clone()) {
            Ok(entry) => out.push(entry),
            Err(err) => {
                tracing::warn!(error = %err, "Skipping malformed board entry");
            }
        }
    }
    Ok(out)
}

fn clean_non_empty_id(id: &str, name: &str) -> Result<String> {
    let trimmed = id.strip_prefix('g').unwrap_or(id).trim();
    if trimmed.is_empty() {
        return Err(ZaloError::InvalidArgument(format!("Missing {name}")));
    }
    Ok(trimmed.to_string())
}

fn normalize_reminder_repeat(item: &mut ReminderItem) {
    if item.repeat == 0
        && !item.params.trim().is_empty()
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&item.params)
        && let Some(rep) = parsed.get("repeat").and_then(value_as_i32)
    {
        item.repeat = rep;
    }
}

fn parse_reminders(val: serde_json::Value) -> Result<Vec<ReminderItem>> {
    let mut items: Vec<ReminderItem> =
        parse_board_entries(val, &["items", "topics", "reminders", "data"])?;
    for item in &mut items {
        normalize_reminder_repeat(item);
    }
    Ok(items)
}

fn parse_pinned_topics(val: serde_json::Value) -> Result<Vec<PinnedTopicItem>> {
    parse_board_entries(val, &["items", "topics", "data"])
}

fn value_as_i64(val: &serde_json::Value) -> Option<i64> {
    match val {
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn parse_pinned_topics_response(
    val: serde_json::Value,
    fallback_version: i64,
) -> Result<PinnedTopicsResponse> {
    let Some(root) = unwrap_nested_data(val)? else {
        return Ok(PinnedTopicsResponse {
            board_version: fallback_version,
            ..Default::default()
        });
    };
    let board_version = root
        .get("boardVersion")
        .or_else(|| root.get("board_version"))
        .or_else(|| root.get("version"))
        .and_then(value_as_i64)
        .unwrap_or(fallback_version);
    let pin_limit = root
        .get("pinLimit")
        .or_else(|| root.get("pin_limit"))
        .and_then(value_as_i32)
        .unwrap_or(0);
    let items = parse_pinned_topics(root)?;
    Ok(PinnedTopicsResponse {
        items,
        board_version,
        pin_limit,
        up_to_date: false,
    })
}

fn build_update_recent_searches_params(
    list_recent: &[RecentSearchItem],
    list_keyword: &[RecentKeywordItem],
    version: i64,
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "list_recent": list_recent,
        "version": version,
        "list_keyword": list_keyword,
        "imei": imei,
    })
}

fn build_set_block_sharing_params(
    clean_id: &str,
    thread_type: ThreadType,
    enabled: bool,
    client_lang: &str,
) -> serde_json::Value {
    serde_json::json!({
        "threadId": clean_id,
        "isGroup": if thread_type == ThreadType::Group { 1 } else { 0 },
        "isEnabled": if enabled { 1 } else { 0 },
        "clientLang": client_lang,
    })
}

fn auto_reply_recurrence(item: &AutoReplyItem) -> Vec<String> {
    if item.recurrence.is_empty() {
        vec!["RRULE:FREQ=DAILY;".to_string()]
    } else {
        item.recurrence.clone()
    }
}

fn build_auto_reply_create_params(item: &AutoReplyItem, cli_lang: &str) -> serde_json::Value {
    serde_json::json!({
        "cliLang": cli_lang,
        "enable": item.enable,
        "content": item.content,
        "startTime": item.start_time,
        "endTime": item.end_time,
        "recurrence": auto_reply_recurrence(item),
        "scope": item.scope,
        "uids": item.uids,
    })
}

fn build_auto_reply_update_params(item: &AutoReplyItem, cli_lang: &str) -> serde_json::Value {
    serde_json::json!({
        "cliLang": cli_lang,
        "id": item.id,
        "enable": item.enable,
        "content": item.content,
        "startTime": item.start_time,
        "endTime": item.end_time,
        "recurrence": auto_reply_recurrence(item),
        "scope": item.scope,
        "uids": item.uids,
    })
}

fn build_auto_reply_delete_params(id: i64, cli_lang: &str) -> serde_json::Value {
    serde_json::json!({
        "cliLang": cli_lang,
        "id": id,
    })
}

fn parse_created_auto_reply(
    val: serde_json::Value,
    fallback: &AutoReplyItem,
) -> Result<AutoReplyItem> {
    let Some(root) = unwrap_nested_data(val)? else {
        return Ok(fallback.clone());
    };
    for key in ["item", "rule", "data"] {
        if let Some(inner) = root.get(key)
            && inner.is_object()
        {
            return Ok(serde_json::from_value(inner.clone())?);
        }
    }
    if root.get("content").is_some() || root.get("scope").is_some() {
        return Ok(serde_json::from_value(root)?);
    }
    let mut created = fallback.clone();
    if let Some(id) = root.get("id").and_then(value_as_i64) {
        created.id = id;
    }
    Ok(created)
}

fn parse_preload_msg_list(
    self_uid: &str,
    val: &serde_json::Value,
    field: &str,
    thread_type: ThreadType,
) -> (Vec<ZaloMessage>, Vec<UndoEvent>, Vec<DeleteMessageEvent>) {
    let Some(arr) = val.get(field).and_then(|v| v.as_array()) else {
        return (Vec::new(), Vec::new(), Vec::new());
    };
    split_raw_messages(self_uid, arr, thread_type, field)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_preload_last_messages_leniently() {
        let payload = serde_json::json!({
            "msgs": [
                { "msgId": "bad", "ts": "invalid" },
                {
                    "msgId": "101",
                    "cliMsgId": "102",
                    "msgType": "webchat",
                    "uidFrom": "0",
                    "idTo": "0",
                    "ts": "1700000001",
                    "content": "Self preview"
                },
                {
                    "msgId": "103",
                    "cliMsgId": "104",
                    "msgType": "webchat",
                    "uidFrom": "20002",
                    "idTo": "0",
                    "ts": 1700000002,
                    "content": "Peer preview"
                },
                {
                    "msgId": "105",
                    "cliMsgId": "106",
                    "msgType": "chat.delete",
                    "uidFrom": "20002",
                    "idTo": "0",
                    "ts": 1700000004,
                    "content": [{ "clientDelMsgId": "104", "globalDelMsgId": "103", "type": 1 }]
                }
            ],
            "groupMsgs": [
                null,
                {
                    "msgId": "201",
                    "cliMsgId": "202",
                    "msgType": "webchat",
                    "uidFrom": "30003",
                    "idTo": "90009",
                    "ts": 1700000003,
                    "content": "Group preview"
                },
                {
                    "msgId": "203",
                    "cliMsgId": "204",
                    "msgType": "chat.undo",
                    "uidFrom": "30003",
                    "idTo": "90009",
                    "ts": 1700000005,
                    "content": { "globalMsgId": 201, "cliMsgId": 202, "deleteMsg": 1, "srcId": 30003, "destId": 90009 }
                }
            ]
        });

        let parsed = parse_preload_last_messages("10001", &payload);
        assert_eq!(parsed.user_msgs.len(), 2);
        assert_eq!(parsed.user_msgs[0].thread_id, "10001");
        assert_eq!(parsed.user_msgs[1].thread_id, "20002");
        assert_eq!(parsed.group_msgs.len(), 1);
        assert_eq!(parsed.group_msgs[0].thread_id, "90009");
        assert_eq!(parsed.undos.len(), 1);
        assert_eq!(parsed.undos[0].content.global_msg_id, "201");
        assert_eq!(parsed.deletes.len(), 1);
        assert_eq!(parsed.deletes[0].targets[0].global_del_msg_id, "103");
    }

    #[test]
    fn parses_preload_nested_page_msgs_clear_unreads_media_store_and_pinned_topics() {
        let preload_nested = serde_json::json!({
            "data": {
                "msgs": [],
                "groupMsgs": [],
                "pageMsgs": [{
                    "msgId": "501",
                    "cliMsgId": "502",
                    "msgType": "webchat",
                    "uidFrom": "40004",
                    "idTo": "0",
                    "ts": 1700000010,
                    "content": "OA preview"
                }],
                "clearUnreads": [{
                    "idTo": "40004",
                    "lastMsgId": "501",
                    "isGroup": 0
                }]
            }
        });
        let preload = parse_preload_last_messages("10001", &preload_nested);
        assert_eq!(preload.page_msgs.len(), 1);
        assert_eq!(preload.page_msgs[0].thread_id, "40004");
        assert_eq!(preload.clear_unreads.len(), 1);
        assert_eq!(preload.clear_unreads[0].id_to, "40004");
        assert_eq!(preload.clear_unreads[0].last_msg_id, "501");

        let media_arr = parse_media_store_preview(serde_json::json!([
            {
                "id": "m1",
                "type": "media",
                "sub_type": 1,
                "src_url": "https://cdn/photo.jpg",
                "thumb_url": "https://cdn/thumb.jpg",
                "width": "800",
                "height": 600,
                "file_size": "12345"
            }
        ]))
        .unwrap();
        assert_eq!(media_arr.items.len(), 1);
        assert_eq!(media_arr.items[0].width, 800);
        assert_eq!(media_arr.items[0].file_size, 12345);
        assert!(!media_arr.has_more);

        let media_obj_bad_item = parse_media_store_preview(serde_json::json!({
            "hasMore": 1,
            "items": [
                "not-an-object",
                {
                    "id": "m2",
                    "type": "file",
                    "file_size": 256
                }
            ]
        }))
        .unwrap();
        assert!(media_obj_bad_item.has_more);
        assert_eq!(media_obj_bad_item.items.len(), 1);
        assert_eq!(media_obj_bad_item.items[0].id, "m2");

        let topics = parse_pinned_topics(serde_json::json!([
            {
                "boardType": 1,
                "data": {
                    "reminderId": 99,
                    "type": 2,
                    "creatorId": 10001,
                    "createTime": 1700000100,
                    "params": { "title": "Pinned", "msgId": "101" }
                }
            },
            {
                "boardType": 0,
                "data": "{\"topicId\":\"100\",\"type\":0,\"params\":{\"title\":\"Stringified\"}}"
            }
        ]))
        .unwrap();
        assert_eq!(topics.len(), 2);
        assert_eq!(topics[0].id, "99");
        assert_eq!(topics[0].topic_type, 2);
        assert!(topics[0].params.contains("Pinned"));
        assert_eq!(topics[1].id, "100");
        assert!(topics[1].params.contains("Stringified"));
    }

    #[test]
    fn normalizes_pin_params_unread_and_lenient_lists() {
        let norm = normalize_board_pin_params(&serde_json::json!({
            "client_msg_id": "111",
            "global_msg_id": "222",
            "needPin": true,
            "title": "hello"
        }));
        assert!(norm.get("needPin").is_none());
        assert_eq!(norm["msgId"], "222");
        assert_eq!(norm["globalMsgId"], "222");
        assert_eq!(norm["cliMsgId"], "111");

        assert_eq!(
            parse_unread_mark_response(serde_json::json!("")).unwrap(),
            GetUnreadMarkResponse::default()
        );
        let mark_str = parse_unread_mark_response(serde_json::json!(
            "{\"status\":\"0\",\"data\":\"{\\\"convsGroup\\\":[{\\\"id\\\":\\\"90001\\\",\\\"cliMsgId\\\":12,\\\"fromUid\\\":0,\\\"ts\\\":1700000100}],\\\"convsUser\\\":[]}\"}"
        ))
        .unwrap();
        assert_eq!(mark_str.data.convs_group.len(), 1);
        assert_eq!(mark_str.data.convs_group[0].id, 90001);
        assert_eq!(
            parse_unread_update_response(serde_json::Value::Null).unwrap(),
            UnreadMarkUpdateResponse::default()
        );

        let todos: Vec<TodoItem> = parse_lenient_vec(
            serde_json::json!({
                "tasks": [
                    null,
                    { "id": "t1", "content": "Ship PR", "assignees": ["1"], "watchers": [] }
                ]
            }),
            &["tasks", "items"],
        )
        .unwrap();
        assert_eq!(todos.len(), 1);
        assert_eq!(todos[0].id, "t1");
        assert_eq!(todos[0].assignees, vec!["1".to_string()]);
    }

    #[test]
    fn board_reminders_todos_and_hidden_conversations_wire_fixes() {
        let board_params = build_list_board_items_params("90001", 0, 1, 20, "", 0, "imei-1");
        assert!(board_params.get("objectData").is_none());
        assert_eq!(board_params["group_id"], "90001");
        assert_eq!(board_params["imei"], "imei-1");

        let board_items: Vec<BoardTopic> = parse_board_entries(
            serde_json::json!({
                "items": [
                    {
                        "boardType": 0,
                        "data": {
                            "topicId": "t-1",
                            "type": 0,
                            "creatorId": "10001",
                            "params": { "title": "Board note" }
                        }
                    },
                    {
                        "boardType": 0,
                        "data": "{\"topicId\":\"t-2\",\"type\":0,\"params\":{\"title\":\"String note\"}}"
                    }
                ]
            }),
            &["items", "topics", "data"],
        )
        .unwrap();
        assert_eq!(board_items.len(), 2);
        assert_eq!(board_items[0].id, "t-1");
        assert_eq!(board_items[1].id, "t-2");

        let (rem_path, rem_params) =
            build_list_reminders_params("90001", ThreadType::Group, 1, 20, "imei-1");
        assert_eq!(rem_path, "/api/board/listReminder");
        let rem_obj: serde_json::Value =
            serde_json::from_str(rem_params["objectData"].as_str().unwrap()).unwrap();
        assert_eq!(rem_obj["board_type"], 1);

        let reminders = parse_reminders(serde_json::json!({
            "items": [
                {
                    "boardType": 1,
                    "data": {
                        "reminderId": "r-1",
                        "type": 0,
                        "startTime": 1_700_000_999_000i64,
                        "repeat": 2,
                        "totalAccept": 3,
                        "params": "{\"title\":\"Standup\"}"
                    }
                }
            ]
        }))
        .unwrap();
        assert_eq!(reminders.len(), 1);
        assert_eq!(reminders[0].id, "r-1");
        assert_eq!(reminders[0].repeat, 2);
        assert_eq!(reminders[0].extra["totalAccept"], 3);

        let (create_rem_path, create_rem_body) = build_create_reminder_params(
            "90001",
            ThreadType::Group,
            "Sync",
            1_700_001_000,
            1,
            "",
            true,
            "10001",
            "imei-1",
        );
        assert_eq!(create_rem_path, "/api/board/topic/createv2");
        assert_eq!(create_rem_body["type"], 0);
        assert_eq!(create_rem_body["pinAct"], 1);

        let (_, create_rem_1on1) = build_create_reminder_params(
            "20002",
            ThreadType::User,
            "Call",
            1_700_001_000,
            0,
            "",
            false,
            "10001",
            "imei-1",
        );
        assert!(create_rem_1on1["objectData"].is_string());
        let oneone_obj: serde_json::Value =
            serde_json::from_str(create_rem_1on1["objectData"].as_str().unwrap()).unwrap();
        assert_eq!(oneone_obj["type"], 0);
        assert_eq!(oneone_obj["needPin"], false);

        let fb_create = build_friendboard_create_params(
            "20002",
            "10001",
            &PinBoardTopicOptions {
                topic_type: 2,
                params: serde_json::json!({ "msgId": "501", "cliMsgId": "502", "title": "Pinned DM" }),
                ..Default::default()
            },
            &normalize_board_pin_params(&serde_json::json!({
                "msgId": "501",
                "cliMsgId": "502",
                "title": "Pinned DM"
            })),
            "vi",
        );
        assert_eq!(fb_create["conversationId"], "20002");
        assert_eq!(fb_create["version"], 0);
        assert_eq!(fb_create["lang"], "vi");
        assert_eq!(fb_create["topic"]["type"], 2);
        assert!(fb_create["topic"]["params"].as_str().unwrap().contains("501"));

        let upd_todo = build_update_todo_body(
            &UpdateTodoInput {
                id: "todo-9".into(),
                content: "Updated task".into(),
                description: "Details".into(),
                assignees: vec!["10001".into()],
                watchers: Vec::new(),
                creator: String::new(),
                status: 1,
                due_date: 1_700_100_000,
                date_default_type: 0,
                extra: None,
                schedule: None,
                update_time: Some(1_700_050_000),
            },
            "10001",
            1_700_050_000,
        )
        .unwrap();
        assert_eq!(upd_todo["id"], "todo-9");
        assert_eq!(upd_todo["creator"], "10001");
        assert_eq!(upd_todo["watchers"], "");
        assert_eq!(upd_todo["updateTime"], 1_700_050_000);

        let note_update = build_update_board_note_params("90001", "t-1", "Updated", false, "imei-1");
        assert_eq!(note_update["pinAct"], 2);
        assert_eq!(note_update["topicId"], "t-1");

        let (upd_1on1_path, upd_1on1_body) = build_update_reminder_params(
            "20002",
            ThreadType::User,
            "r-1",
            "Edited",
            1_700_002_000,
            3,
            "",
            false,
            "10001",
            "imei-1",
        );
        assert_eq!(upd_1on1_path, "/api/board/oneone/update");
        let upd_obj: serde_json::Value =
            serde_json::from_str(upd_1on1_body["objectData"].as_str().unwrap()).unwrap();
        assert_eq!(upd_obj["creatorUid"], "10001");
        assert_eq!(upd_obj["toUid"], "20002");
        assert_eq!(upd_obj["reminderId"], "r-1");
        assert_eq!(upd_obj["params"]["title"], "Edited");
        assert_eq!(upd_obj["needPin"], false);
        assert_eq!(upd_obj["repeat"], 3);

        let list_todo_params = build_list_todos_params(None, None, 0, 20, 0).unwrap();
        assert_eq!(list_todo_params["scrollId"], "");
        assert!(list_todo_params["queries"].is_string());

        let create_todo_body = build_create_todo_body(
            &CreateTodoInput {
                content: "Task".into(),
                description: "Desc".into(),
                assignees: vec!["10001".into()],
                watchers: Vec::new(),
                ..Default::default()
            },
            "imei-1",
        )
        .unwrap();
        assert_eq!(create_todo_body["watchers"], "");

        let hidden_with_pin = parse_hidden_conversations(serde_json::json!({
            "pin": "d41d8cd98f00b204e9800998ecf8427e",
            "threads": [
                { "thread_id": "20002", "is_group": 0 },
                { "threadId": "90001", "isGroup": 1 }
            ]
        }))
        .unwrap();
        assert_eq!(hidden_with_pin.pin, "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hidden_with_pin.threads.len(), 2);
        assert!(!hidden_with_pin.threads[0].is_group);
        assert!(hidden_with_pin.threads[1].is_group);

        let hidden_null_pin = parse_hidden_conversations(serde_json::json!({
            "pin": null,
            "threads": []
        }))
        .unwrap();
        assert_eq!(hidden_null_pin.pin, "");
        assert!(hidden_null_pin.threads.is_empty());
    }

    #[tokio::test]
    async fn media_store_guard_last_seen_batch_and_reminder_responses() {
        assert_eq!(normalize_media_store_type("photo"), "media");
        assert_eq!(normalize_media_store_type("PHOTO"), "media");
        assert_eq!(normalize_media_store_type("file"), "file");

        let (rm_group_url, rm_group_body) = build_remove_media_store_params(
            "https://ms.zalo.me",
            "90001",
            false,
            "media",
            "m-1",
        );
        assert_eq!(rm_group_url, "https://ms.zalo.me/api/mediastore/remove");
        assert_eq!(rm_group_body["group_id"], "90001");
        assert_eq!(rm_group_body["media_id"], "m-1");

        let (rm_cloud_url, rm_cloud_body) = build_remove_media_store_params(
            "https://ms2.zalo.me",
            "send2me_1",
            true,
            "file",
            "m-2",
        );
        assert_eq!(rm_cloud_url, "https://ms2.zalo.me/api/media/oneone/remove");
        assert!(rm_cloud_body.get("group_id").is_none());
        assert_eq!(rm_cloud_body["media_type"], "file");

        let last_seen = build_last_seen_batch_params(&["90001"], &["20002", "30003"]);
        let inner: serde_json::Value =
            serde_json::from_str(last_seen["param"].as_str().unwrap()).unwrap();
        assert_eq!(inner["group"], serde_json::json!(["90001"]));
        assert_eq!(inner["oneone"], serde_json::json!(["20002", "30003"]));

        let rem_resps = parse_reminder_responses(serde_json::json!({
            "data": {
                "acceptMember": ["10001", { "uid": "20002" }, { "userId": 30003 }],
                "reject_member": [{ "id": "40004" }, 50005]
            }
        }))
        .unwrap();
        assert_eq!(rem_resps.accept_members, vec!["10001", "20002", "30003"]);
        assert_eq!(rem_resps.reject_members, vec!["40004", "50005"]);

        let rem_alt = parse_reminder_responses(serde_json::json!({
            "accept": ["10001"],
            "reject": []
        }))
        .unwrap();
        assert_eq!(rem_alt.accept_members, vec!["10001"]);
        assert!(rem_alt.reject_members.is_empty());

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei".into(),
            secret_key: "key".into(),
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: crate::version::ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: crate::models::LoginInfo::default(),
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        session.login_info.send2me_id = "999999".into();
        let client = ZaloClient::from_session(session).unwrap();
        let empty_user_media = client
            .get_media_store_list("20002", ThreadType::User, false, "photo", Some(20), None)
            .await
            .unwrap();
        assert!(empty_user_media.items.is_empty());
        assert!(!empty_user_media.has_more);

        let share = build_share_poll_params(54321, "imei-1");
        assert_eq!(share["poll_id"], 54321);
        assert_eq!(share["imei"], "imei-1");

        let verify = build_verify_todos_params("cur-9", 1700000, "imei-2");
        assert_eq!(verify["scrollId"], "cur-9");
        assert_eq!(verify["lastUpdatedTime"], 1700000);
        assert_eq!(verify["imei"], "imei-2");
    }

    #[test]
    fn wave1_conversation_builders_and_parsers() {
        let resp = parse_pinned_topics_response(
            serde_json::json!({
                "items": [{ "topicId": "t-1", "type": 2 }],
                "boardVersion": 42,
                "pinLimit": 10
            }),
            0,
        )
        .unwrap();
        assert!(!resp.up_to_date);
        assert_eq!(resp.board_version, 42);
        assert_eq!(resp.pin_limit, 10);
        assert_eq!(resp.items.len(), 1);
        assert_eq!(resp.items[0].id, "t-1");

        let bs_params = build_set_block_sharing_params("90001", ThreadType::Group, true, "vi");
        assert_eq!(bs_params["threadId"], "90001");
        assert_eq!(bs_params["isGroup"], 1);
        assert_eq!(bs_params["isEnabled"], 1);
        assert_eq!(bs_params["clientLang"], "vi");

        let recent_body = build_update_recent_searches_params(
            &[RecentSearchItem {
                id: "20002".into(),
                item_type: 0,
                last_update_time: 100,
            }],
            &[RecentKeywordItem {
                key: "hello".into(),
                last_update_time: 200,
            }],
            5,
            "imei-r",
        );
        assert_eq!(recent_body["version"], 5);
        assert_eq!(recent_body["list_recent"][0]["id"], "20002");
        assert_eq!(recent_body["list_keyword"][0]["key"], "hello");

        let ar_item = AutoReplyItem {
            id: 77,
            enable: true,
            content: "Busy right now".into(),
            start_time: 10,
            end_time: 20,
            recurrence: Vec::new(),
            scope: 2,
            uids: vec!["20002".into()],
            ..Default::default()
        };
        let create_ar = build_auto_reply_create_params(&ar_item, "vi");
        assert_eq!(create_ar["recurrence"], serde_json::json!(["RRULE:FREQ=DAILY;"]));
        assert_eq!(create_ar["scope"], 2);
        assert_eq!(create_ar["uids"], serde_json::json!(["20002"]));
        let update_ar = build_auto_reply_update_params(&ar_item, "vi");
        assert_eq!(update_ar["id"], 77);
        let del_ar = build_auto_reply_delete_params(77, "en");
        assert_eq!(del_ar["id"], 77);
        assert_eq!(del_ar["cliLang"], "en");
    }

    #[tokio::test]
    async fn wave1_pinned_topics_265_and_auto_reply_http() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key = "0123456789abcdef0123456789abcdef";
        let key_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            key.as_bytes(),
        );
        let key_srv = key_b64.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, String, String)>::new()));
        let captured_srv = captured.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let key_srv = key_srv.clone();
                let captured_srv = captured_srv.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdr_str = String::from_utf8_lossy(&buf[..hdr_end]);
                            let content_len = hdr_str
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok())?
                                })
                                .unwrap_or(0);
                            if buf.len() >= hdr_end + 4 + content_len {
                                let body_str = String::from_utf8_lossy(&buf[hdr_end + 4..hdr_end + 4 + content_len]).to_string();
                                let first_line = hdr_str.lines().next().unwrap_or_default();
                                let mut parts = first_line.split_whitespace();
                                let method = parts.next().unwrap_or_default().to_string();
                                let path_q = parts.next().unwrap_or_default().to_string();
                                captured_srv.lock().unwrap().push((method.clone(), path_q.clone(), body_str.clone()));

                                let (err_code, data_val) = if path_q.starts_with("/api/board/pin/list") {
                                    (265, serde_json::Value::String(String::new()))
                                } else if path_q.starts_with("/api/autoreply/create") {
                                    let inner = serde_json::json!({
                                        "error_code": 0,
                                        "error_message": "",
                                        "data": { "id": 909, "enable": true, "content": "AFK", "scope": 0, "uids": [] }
                                    });
                                    let enc = crypto::encode_aes(&key_srv, &inner.to_string()).unwrap();
                                    (0, serde_json::Value::String(enc))
                                } else {
                                    let inner = serde_json::json!({
                                        "error_code": 0,
                                        "error_message": "",
                                        "data": { "status": 0 }
                                    });
                                    let enc = crypto::encode_aes(&key_srv, &inner.to_string()).unwrap();
                                    (0, serde_json::Value::String(enc))
                                };
                                let payload = serde_json::json!({
                                    "error_code": err_code,
                                    "error_message": "",
                                    "data": data_val
                                })
                                .to_string();
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = sock.write_all(resp.as_bytes()).await;
                                break;
                            }
                        }
                    }
                });
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-w1".into(),
            secret_key: key_b64.clone(),
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: crate::version::ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: crate::models::LoginInfo::default(),
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        let base = format!("http://{addr}");
        session.login_info.zpw_service_map_v3.group_board = vec![base.clone()];
        session.login_info.zpw_service_map_v3.auto_reply = vec![base];
        let client = ZaloClient::from_session(session).unwrap();

        let pinned = client
            .get_pinned_topics_with_version("90001", ThreadType::Group, 55)
            .await
            .unwrap();
        assert!(pinned.up_to_date);
        assert_eq!(pinned.board_version, 55);
        assert!(pinned.items.is_empty());

        let created = client
            .create_auto_reply(&AutoReplyItem {
                enable: true,
                content: "AFK".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(created.id, 909);

        let del = client.delete_auto_reply(909).await.unwrap();
        assert_eq!(del.status, 0);

        let reqs = captured.lock().unwrap();
        let ar_create = reqs
            .iter()
            .find(|(_, pq, _)| pq.starts_with("/api/autoreply/create"))
            .unwrap();
        assert_eq!(ar_create.0, "POST");
        assert!(ar_create.1.contains("params="));
        assert!(ar_create.2.is_empty());

        srv.abort();
    }

    #[tokio::test]
    async fn wave1_fallback_lp_allows_0_and_limits_721() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key = "0123456789abcdef0123456789abcdef";
        let key_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            key.as_bytes(),
        );
        let key_srv = key_b64.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let captured_srv = captured.clone();
        let call_count = std::sync::Arc::new(AtomicUsize::new(0));
        let call_srv = call_count.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let key_srv = key_srv.clone();
                let captured_srv = captured_srv.clone();
                let call_srv = call_srv.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            let req_str = String::from_utf8_lossy(&buf);
                            let path_q = req_str
                                .lines()
                                .next()
                                .unwrap_or_default()
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or_default()
                                .to_string();
                            captured_srv.lock().unwrap().push(path_q);

                            let idx = call_srv.fetch_add(1, Ordering::SeqCst);
                            let payload = if idx == 0 {
                                let inner = serde_json::json!({
                                    "error_code": 0,
                                    "error_message": "",
                                    "data": { "status": 0, "retryAfter": 0 }
                                });
                                let enc = crypto::encode_aes(&key_srv, &inner.to_string()).unwrap();
                                serde_json::json!({
                                    "error_code": 0,
                                    "error_message": "",
                                    "data": enc
                                })
                                .to_string()
                            } else {
                                serde_json::json!({
                                    "error_code": 721,
                                    "error_message": "LimitFallback",
                                    "data": ""
                                })
                                .to_string()
                            };

                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                payload.len(),
                                payload
                            );
                            let _ = sock.write_all(resp.as_bytes()).await;
                            break;
                        }
                    }
                });
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-flp".into(),
            secret_key: key_b64.clone(),
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: crate::version::ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: crate::models::LoginInfo::default(),
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        session.login_info.zpw_service_map_v3.fallback_lp = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        assert!(client.request_fallback_lp("   ", 0).await.is_err());

        let allowed = client
            .request_fallback_lp("wss://ws1-msg.chat.zalo.me", 1_730_000_111)
            .await
            .unwrap();
        assert!(allowed.allowed);
        assert_eq!(allowed.error_code, 0);
        assert_eq!(allowed.data["retryAfter"], 0);

        let limited = client
            .request_fallback_lp("wss://ws2-msg.chat.zalo.me", 1_730_000_222)
            .await
            .unwrap();
        assert!(!limited.allowed);
        assert_eq!(limited.error_code, 721);
        assert_eq!(limited.error_message, "LimitFallback");
        assert!(limited.data.is_null());

        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let parsed = url::Url::parse(&format!("http://localhost{}", reqs[0])).unwrap();
        assert_eq!(parsed.path(), "/api/flp/sn");
        let enc_param = parsed
            .query_pairs()
            .find_map(|(k, v)| (k == "params").then(|| v.into_owned()))
            .unwrap();
        let params: serde_json::Value =
            serde_json::from_str(&crypto::decode_aes(&key_b64, &enc_param).unwrap()).unwrap();
        assert_eq!(params["type"], 4);
        assert_eq!(params["time_to_finish"], 0);
        assert!(params["direct_error"].is_null());
        assert_eq!(params["session_errors"], serde_json::json!([]));
        assert_eq!(params["last_socket_connected"], 1_730_000_111);
        assert_eq!(params["endpoint"], "wss://ws1-msg.chat.zalo.me");

        srv.abort();
    }

    #[tokio::test]
    async fn poll_long_poll_endpoint_sends_raw_params_and_decrypts_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"0123456789abcdef",
        );
        let key_srv = key_b64.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_pq = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let cap_srv = captured_pq.clone();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let req = String::from_utf8_lossy(&buf);
            let path_q = req
                .lines()
                .next()
                .unwrap_or("")
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .to_string();
            *cap_srv.lock().unwrap() = path_q;

            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "msgs": [{ "msgId": "901" }], "lastActionId": "act_99" }
            });
            let enc = crypto::encode_aes(&key_srv, &inner.to_string()).unwrap();
            let outer = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": enc
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                outer.len(),
                outer
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });

        let session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-lp".into(),
            secret_key: key_b64,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: crate::version::ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: crate::models::LoginInfo::default(),
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        let client = ZaloClient::from_session(session).unwrap();

        assert!(client.poll_long_poll_endpoint("  ", "{}", 5).await.is_err());

        let raw_params = r#"{"lastActionId":"act_1"}"#;
        let data = client
            .poll_long_poll_endpoint(&format!("http://{addr}/"), raw_params, 5)
            .await
            .unwrap();
        assert_eq!(data["lastActionId"], "act_99");
        assert_eq!(data["msgs"][0]["msgId"], "901");

        let pq = captured_pq.lock().unwrap().clone();
        let parsed = url::Url::parse(&format!("http://localhost{pq}")).unwrap();
        assert_eq!(parsed.path(), "/");
        let qmap: HashMap<String, String> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert!(qmap.contains_key("zpw_ver"));
        assert!(qmap.contains_key("zpw_type"));
        assert_eq!(qmap.get("params").map(String::as_str), Some(raw_params));
        assert!(
            qmap.get("ts")
                .and_then(|s| s.parse::<i64>().ok())
                .is_some_and(|t| t > 0)
        );

        let _ = srv.await;
    }

    #[tokio::test]
    async fn poll_long_poll_endpoint_returns_direct_decrypted_payload_without_inner_envelope() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"0123456789abcdef",
        );
        let key_srv = key_b64.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }

            let direct_payload = serde_json::json!({
                "msgs": [{ "msgId": "902", "content": "hi" }],
                "lastActionId": 123
            });
            let enc = crypto::encode_aes(&key_srv, &direct_payload.to_string()).unwrap();
            let outer = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": enc
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                outer.len(),
                outer
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });

        let session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-lp".into(),
            secret_key: key_b64,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: crate::version::ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: crate::models::LoginInfo::default(),
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        let client = ZaloClient::from_session(session).unwrap();

        let data = client
            .poll_long_poll_endpoint(&format!("http://{addr}/"), r#"{"lastActionId":"0"}"#, 5)
            .await
            .unwrap();
        assert_eq!(data["lastActionId"], 123);
        assert_eq!(data["msgs"][0]["msgId"], "902");

        let _ = srv.await;
    }

    #[tokio::test]
    async fn pull_mobile_msg_and_cancel_roundtrip_over_http() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let pq = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let (path, query) = pq.split_once('?').unwrap_or((pq.as_str(), ""));
                let enc_p = query
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("params="))
                    .unwrap_or("");
                let dec_p = percent_decode_str(enc_p).decode_utf8().unwrap();
                let dec_json: serde_json::Value =
                    serde_json::from_str(&crypto::decode_aes(&key_srv, &dec_p).unwrap()).unwrap();
                cap_srv.lock().unwrap().push((path.to_string(), dec_json));

                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful.",
                    "data": { "status": 0 },
                });
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful.",
                    "data": crypto::encode_aes(&key_srv, &inner.to_string()).unwrap(),
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    outer.len(),
                    outer
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-pull".into(),
            secret_key: key_b64,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: crate::version::ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: crate::models::LoginInfo::default(),
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        session.login_info.zpw_service_map_v3.file = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let res1 = client
            .pull_mobile_msg("DEV-PC", "pk_123", 100, 10, true, "tmp_456")
            .await
            .unwrap();
        assert_eq!(res1.status, 0);

        let res1_zero = client
            .pull_mobile_msg("DEV-PC", "pk_123", 0, 0, false, "")
            .await
            .unwrap();
        assert_eq!(res1_zero.status, 0);

        let res2 = client
            .cancel_pull_mobile_msg("DEV-PC", "pk_123")
            .await
            .unwrap();
        assert_eq!(res2.status, 0);

        assert!(
            client
                .request_sync_v2_http("  ", &serde_json::json!({"syncId": "s1"}))
                .await
                .is_err()
        );
        let sync2_payload = serde_json::json!({
            "syncId": "sync_v2_1",
            "syncType": 0,
            "ver": 1
        });
        let res3 = client
            .request_sync_v2_http("req_12888", &sync2_payload)
            .await
            .unwrap();
        assert_eq!(res3["status"], 0);

        {
            let log = captured.lock().unwrap();
            assert_eq!(log.len(), 4);
            assert_eq!(log[0].0, "/api/message/pull_mobile_msg");
            assert_eq!(log[0].1["pc_name"], "DEV-PC");
            assert_eq!(log[0].1["public_key"], "pk_123");
            assert_eq!(log[0].1["from_seq_id"], 101);
            assert_eq!(log[0].1["min_seq_id"], 10);
            assert_eq!(log[0].1["is_retry"], 1);
            assert_eq!(log[0].1["temp_key"], "tmp_456");
            assert_eq!(log[0].1["imei"], "imei-pull");

            assert_eq!(log[1].0, "/api/message/pull_mobile_msg");
            assert_eq!(log[1].1["from_seq_id"], 0);
            assert_eq!(log[1].1["is_retry"], 0);

            assert_eq!(log[2].0, "/api/message/cancel_pull_mobile_msg");
            assert_eq!(log[2].1["pc_name"], "DEV-PC");
            assert_eq!(log[2].1["public_key"], "pk_123");
            assert_eq!(log[2].1["imei"], "imei-pull");

            assert_eq!(log[3].0, "/api/transfer-sync-v2/request-sync");
            assert_eq!(log[3].1["reqId"], "req_12888");
            let parsed_data: serde_json::Value =
                serde_json::from_str(log[3].1["data"].as_str().unwrap()).unwrap();
            assert_eq!(parsed_data, sync2_payload);
        }

        let _ = srv.await;
    }

    #[tokio::test]
    async fn update_conversation_label_v2_preserves_emoji_in_payload() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::with_capacity(4096);
            let mut tmp = [0u8; 2048];
            let header_end;
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
            }
            let header = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let path = header
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("")
                .split('?')
                .next()
                .unwrap_or("")
                .to_string();
            let clen = header
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            while buf.len() < header_end + clen {
                let n = sock.read(&mut tmp).await.unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&tmp[..n]);
            }
            let body = String::from_utf8_lossy(&buf[header_end..header_end + clen]).to_string();
            let enc_p = body
                .split('&')
                .find_map(|kv| kv.strip_prefix("params="))
                .unwrap_or("");
            let dec_p = percent_decode_str(enc_p).decode_utf8().unwrap();
            let dec_json: serde_json::Value =
                serde_json::from_str(&crypto::decode_aes(&key_srv, &dec_p).unwrap()).unwrap();
            cap_srv.lock().unwrap().push((path, dec_json));

            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "Successful.",
                "data": {
                    "labelData": [{
                        "id": "lbl_1",
                        "text": "VIP",
                        "textKey": "vip",
                        "color": "#ff0000",
                        "emoji": "⭐",
                        "offset": 2,
                        "conversations": ["20002"]
                    }],
                    "version": 12,
                    "lastUpdateTime": 1700000000
                }
            });
            let outer = serde_json::json!({
                "error_code": 0,
                "error_message": "Successful.",
                "data": crypto::encode_aes(&key_srv, &inner.to_string()).unwrap(),
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                outer.len(),
                outer
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-lbl".into(),
            secret_key: key_b64,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: crate::version::ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: crate::models::LoginInfo::default(),
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        session.login_info.zpw_service_map_v3.label = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let add_ids = vec!["20002".to_string()];
        let remove_ids = vec!["30003".to_string()];
        let resp = client
            .update_conversation_label_v2("lbl_1", " VIP ", "#ff0000", "⭐", 2, &add_ids, &remove_ids)
            .await
            .unwrap();
        assert_eq!(resp.version, 12);
        assert_eq!(resp.label_data.len(), 1);
        assert_eq!(resp.label_data[0].emoji, "⭐");

        let log = captured.lock().unwrap().clone();
        let _ = srv.await;
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].0, "/api/convlabel/manage/update");
        let label_info: serde_json::Value =
            serde_json::from_str(log[0].1["labelInfo"].as_str().unwrap()).unwrap();
        assert_eq!(label_info["id"], "lbl_1");
        assert_eq!(label_info["text"], "VIP");
        assert_eq!(label_info["color"], "#ff0000");
        assert_eq!(label_info["emoji"], "⭐");
        assert_eq!(label_info["offset"], 2);
        assert_eq!(log[0].1["add"], serde_json::json!(["20002"]));
        assert_eq!(log[0].1["remove"], serde_json::json!(["30003"]));
    }

    #[test]
    fn cap_preview_cursors_and_parse_offline_groups_behave_deterministically() {
        let mut small = HashMap::new();
        small.insert("u1".to_string(), "10".to_string());
        assert_eq!(cap_preview_cursors(&small, 0), HashMap::new());
        assert_eq!(cap_preview_cursors(&small, 40), small);

        let mut many = HashMap::new();
        for i in 1..=45u32 {
            many.insert(format!("t_{i:02}"), (1000 + i).to_string());
        }
        many.insert("tie_b".to_string(), "1045".to_string());
        many.insert("tie_a".to_string(), "1045".to_string());
        let capped = cap_preview_cursors(&many, MAX_PRELOAD_PREVIEW_CURSORS);
        assert_eq!(capped.len(), MAX_PRELOAD_PREVIEW_CURSORS);
        assert!(capped.contains_key("tie_a"));
        assert!(capped.contains_key("tie_b"));
        assert!(!capped.contains_key("t_01"));
        assert!(!capped.contains_key("t_07"));
        assert!(capped.contains_key("t_08"));

        let parsed = parse_offline_groups_response(&serde_json::json!({
            "grids": ["g90001", 90002u64, " 90001 ", "0", 0, "g0", "", "g"],
            "evict": "True"
        }));
        assert_eq!(
            parsed,
            OfflineGroupsResponse {
                grids: vec!["90001".into(), "90002".into()],
                evict: true,
            }
        );

        assert_eq!(
            parse_offline_groups_response(&serde_json::json!({
                "grids": [],
                "evict": 0
            })),
            OfflineGroupsResponse {
                grids: Vec::new(),
                evict: false,
            }
        );
        assert!(
            parse_offline_groups_response(&serde_json::json!({ "evict": 2 })).evict
        );
        assert!(
            parse_offline_groups_response(&serde_json::json!({ "evict": "1" })).evict
        );
        assert!(
            parse_offline_groups_response(&serde_json::json!({ "evict": true })).evict
        );
    }

    #[tokio::test]
    async fn preview_cursors_retry_on_414_431_and_gr_ofl_roundtrip_over_http() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            for idx in 0..5 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&buf);
                let pq = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                let (path, query) = pq.split_once('?').unwrap_or((pq.as_str(), ""));
                let enc_p = query
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("params="))
                    .unwrap_or("");
                let dec_p = percent_decode_str(enc_p).decode_utf8().unwrap();
                let dec_json: serde_json::Value =
                    serde_json::from_str(&crypto::decode_aes(&key_srv, &dec_p).unwrap()).unwrap();
                cap_srv.lock().unwrap().push((path.to_string(), dec_json));

                let resp = match idx {
                    0 => {
                        let body = "URI Too Long";
                        format!(
                            "HTTP/1.1 414 URI Too Long\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    2 => {
                        let body = "Request Header Fields Too Large";
                        format!(
                            "HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    1 | 3 => {
                        let inner = serde_json::json!({
                            "error_code": 0,
                            "error_message": "Successful.",
                            "data": {
                                "msgs": [{
                                    "msgId": "701",
                                    "cliMsgId": "702",
                                    "msgType": "webchat",
                                    "uidFrom": "20002",
                                    "idTo": "0",
                                    "ts": 1700000001,
                                    "content": "Retried preview"
                                }],
                                "groupMsgs": [],
                                "pageMsgs": []
                            }
                        });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "error_message": "",
                            "data": crypto::encode_aes(&key_srv, &inner.to_string()).unwrap(),
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            outer.len(),
                            outer
                        )
                    }
                    _ => {
                        let inner = serde_json::json!({
                            "error_code": 0,
                            "error_message": "",
                            "data": {
                                "grids": ["g90001", 90002u64, "90001", "0"],
                                "evict": 1
                            }
                        });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "error_message": "",
                            "data": crypto::encode_aes(&key_srv, &inner.to_string()).unwrap(),
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            outer.len(),
                            outer
                        )
                    }
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-prev".into(),
            secret_key: key_b64,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: crate::version::ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: crate::models::LoginInfo::default(),
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        session.login_info.zpw_service_map_v3.conversation = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let mut cursors = HashMap::new();
        for i in 1..=50u32 {
            cursors.insert(format!("u{i}"), (100 + i).to_string());
        }

        let res_414 = client
            .get_last_messages_for_preview_with_cursors(&cursors)
            .await
            .unwrap();
        assert_eq!(res_414.user_msgs.len(), 1);
        assert_eq!(res_414.user_msgs[0].msg_id, "701");

        let res_431 = client
            .get_last_messages_for_preview_with_cursors(&cursors)
            .await
            .unwrap();
        assert_eq!(res_431.user_msgs.len(), 1);

        let gr_ofl = client
            .get_groups_with_offline_messages(" 511_1 ", "0")
            .await
            .unwrap();
        assert_eq!(
            gr_ofl,
            OfflineGroupsResponse {
                grids: vec!["90001".into(), "90002".into()],
                evict: true,
            }
        );

        let _ = srv.await;
        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 5);
        let first_map: HashMap<String, String> =
            serde_json::from_str(log[0].1["threadIdLocalMsgId"].as_str().unwrap()).unwrap();
        assert_eq!(first_map.len(), MAX_PRELOAD_PREVIEW_CURSORS);
        assert_eq!(log[1].1["threadIdLocalMsgId"], "{}");
        assert_eq!(log[3].1["threadIdLocalMsgId"], "{}");
        assert_eq!(log[4].0, "/api/conv/cm/grOfl");
        assert_eq!(log[4].1["queueInfo"], "511_1");
        assert_eq!(log[4].1["lastActId"], "1");
        assert_eq!(log[4].1["lastMsgId"], "-1");
        assert!(log[4].1.get("imei").is_none());
    }
}
