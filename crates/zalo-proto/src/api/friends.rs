use std::collections::{BTreeMap, HashMap};

use chrono::{NaiveDate, Utc};
use reqwest::multipart::{Form, Part};

use crate::client::ZaloClient;
use crate::crypto;
use crate::error::{Result, ZaloError};
use crate::models::{
    AccountSettings, AliasListResponse, AvatarListResponse, AvatarSize, BizProfileInfo,
    BlockedUsersResponse, ClientUpdateInfo, CommonGroupsEntry, EmojiStatusConfigItem,
    EmojiStatusFriendsResponse, FindUserResult, FriendOnlinesResponse, FriendRequestStatus,
    FullAvatarInfo, LastOnlineResponse, LinkedDevicesResponse, ProfileExtraInfo, ProfileRankInfo,
    RecommendedFriendItem, SentFriendRequestItem, StatusResponse, User, UserInfoResponse,
    ZpwServiceMap,
};

impl ZaloClient {
    /// Fetches the authenticated account's own profile (`/api/social/profile/me-v2`).
    pub async fn fetch_account_info(&self) -> Result<User> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/me-v2");
        let params = build_fetch_account_info_params(self.imei());
        let os_code = profile_os_query_value();
        let val = self
            .get_encrypted_value(&url_str, &params, &[("os", os_code)])
            .await?;

        parse_me_v2_user(val)
    }

    /// Fetches all friends for the authenticated account.
    pub async fn get_all_friends(
        &self,
        count: u32,
        page: u32,
        avatar_size: AvatarSize,
    ) -> Result<Vec<User>> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/friend/getfriends");
        let params = serde_json::json!({
            "incInvalid": 1,
            "page": page,
            "count": count,
            "avatar_size": avatar_size.as_u16(),
            "actiontime": 0,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(Vec::new());
        };
        let Some(arr) = parsed.as_array() else {
            return Ok(Vec::new());
        };
        Ok(arr
            .iter()
            .filter_map(|item| match serde_json::from_value::<User>(item.clone()) {
                Ok(u) => Some(u),
                Err(err) => {
                    tracing::warn!(error = %err, "Skipping malformed User entry in get_all_friends");
                    None
                }
            })
            .collect())
    }

    /// Fetches profile details for one or more user IDs.
    pub async fn get_user_info(
        &self,
        user_ids: &[&str],
        avatar_size: AvatarSize,
    ) -> Result<UserInfoResponse> {
        if user_ids.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing user_ids".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/friend/getprofiles/v2");

        let mapped_ids: Vec<String> = user_ids
            .iter()
            .map(|id| {
                if id.contains('_') {
                    (*id).to_string()
                } else {
                    format!("{id}_0")
                }
            })
            .collect();

        let params = serde_json::json!({
            "phonebook_version": self.server_info().extra_ver.phonebook,
            "friend_pversion_map": mapped_ids,
            "avatar_size": avatar_size.as_u16(),
            "language": self.language(),
            "show_online_status": 1,
            "imei": self.imei(),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(UserInfoResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Looks up a user by phone number (returns `Ok(None)` if not found / error code `216`).
    pub async fn find_user(
        &self,
        phone_number: &str,
        avatar_size: AvatarSize,
    ) -> Result<Option<FindUserResult>> {
        let normalized_phone = normalize_phone_number(phone_number, self.language())?;

        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/profile/get");
        let params = serde_json::json!({
            "phone": normalized_phone,
            "avatar_size": avatar_size.as_u16(),
            "language": self.language(),
            "imei": self.imei(),
            "reqSrc": 40,
        });

        match self.get_encrypted_value(&url_str, &params, &[]).await {
            Ok(val) => {
                let Some(parsed) = parse_value_if_json_str(val)? else {
                    return Ok(None);
                };
                Ok(Some(serde_json::from_value(parsed)?))
            }
            Err(ZaloError::Api {
                code: Some(216), ..
            }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Lists currently online friends and parses any JSON-wrapped status strings.
    pub async fn get_friend_onlines(&self) -> Result<FriendOnlinesResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/friend/onlines");
        let params = serde_json::json!({
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(FriendOnlinesResponse::default());
        };
        let mut resp: FriendOnlinesResponse = serde_json::from_value(parsed)?;
        for online in &mut resp.onlines {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&online.status)
                && let Some(inner) = parsed.get("status").and_then(|s| s.as_str())
            {
                online.status = inner.to_string();
            }
        }
        Ok(resp)
    }

    /// Fetches the last-seen online timestamp for `uid`.
    pub async fn last_online(&self, uid: &str) -> Result<LastOnlineResponse> {
        self.last_online_with_conv_type(uid, 1).await
    }

    /// Fetches the last-seen online timestamp for `uid` with explicit `conv_type` (`0` stranger, `1` friend, `2` OA).
    pub async fn last_online_with_conv_type(
        &self,
        uid: &str,
        conv_type: i32,
    ) -> Result<LastOnlineResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/lastOnline");
        let params = serde_json::json!({
            "uid": uid,
            "conv_type": conv_type,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(LastOnlineResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Sends a friend request with greeting `msg` to `user_id`.
    pub async fn send_friend_request(&self, msg: &str, user_id: &str) -> Result<()> {
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/sendreq");
        let src_params = serde_json::json!({ "uidTo": user_id }).to_string();
        let params = serde_json::json!({
            "toid": user_id,
            "msg": msg,
            "reqsrc": 30,
            "imei": self.imei(),
            "language": self.language(),
            "srcParams": src_params,
        });
        let _ = self.post_encrypted_value(&url_str, &params, &[]).await?;
        Ok(())
    }

    /// Accepts an incoming friend request from `friend_id`.
    pub async fn accept_friend_request(&self, friend_id: &str) -> Result<()> {
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/accept");
        let params = serde_json::json!({
            "fid": friend_id,
            "language": self.language(),
        });
        let _ = self.post_encrypted_value(&url_str, &params, &[]).await?;
        Ok(())
    }

    /// Rejects an incoming friend request from `friend_id`.
    pub async fn reject_friend_request(&self, friend_id: &str) -> Result<()> {
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/reject");
        let params = serde_json::json!({
            "fid": friend_id,
        });
        let _ = self.post_encrypted_value(&url_str, &params, &[]).await?;
        Ok(())
    }

    /// Lists outgoing sent friend requests (returns empty map on Zalo code `112`).
    pub async fn get_sent_friend_requests(
        &self,
    ) -> Result<HashMap<String, SentFriendRequestItem>> {
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/requested/list");
        let params = serde_json::json!({
            "imei": self.imei(),
        });
        match self.get_encrypted_value(&url_str, &params, &[]).await {
            Ok(val) => {
                let Some(parsed) = parse_value_if_json_str(val)? else {
                    return Ok(HashMap::new());
                };
                Ok(serde_json::from_value(parsed)?)
            }
            Err(ZaloError::Api {
                code: Some(112), ..
            }) => Ok(HashMap::new()),
            Err(err) => Err(err),
        }
    }

    /// Removes `friend_id` from the friend list.
    pub async fn remove_friend(&self, friend_id: &str) -> Result<()> {
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/remove");
        let params = serde_json::json!({
            "fid": friend_id,
            "imei": self.imei(),
        });
        let _ = self.post_encrypted_value(&url_str, &params, &[]).await?;
        Ok(())
    }

    /// Lists recommended friends (`/api/friend/recommendsv2/list`).
    pub async fn get_recommended_friends(&self) -> Result<Vec<RecommendedFriendItem>> {
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/recommendsv2/list");
        let params = serde_json::json!({
            "imei": self.imei(),
        });
        let mut val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        if let Some(s) = val.as_str() {
            if s.trim().is_empty() {
                return Ok(Vec::new());
            }
            val = serde_json::from_str(s)?;
        }
        if val.is_null() {
            return Ok(Vec::new());
        }
        Ok(parse_recommended_friends(&val))
    }

    /// Dismisses a recommended friend suggestion (`/api/friend/recommendsv2/remove`).
    pub async fn remove_recommended_friend(
        &self,
        uid: &str,
        src: i32,
        rec_type: i32,
    ) -> Result<StatusResponse> {
        let clean_uid = uid.trim();
        if clean_uid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing uid".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/recommendsv2/remove");
        let params = serde_json::json!({
            "uid": clean_uid,
            "src": src,
            "type": rec_type,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Batch-fetches QR code URLs for user IDs (`/api/friend/mget-qr`).
    pub async fn get_user_qr_codes(&self, uids: &[&str]) -> Result<HashMap<String, String>> {
        let clean_uids: Vec<&str> = uids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        if clean_uids.is_empty() {
            return Ok(HashMap::new());
        }
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/mget-qr");
        let params = serde_json::json!({
            "fids": clean_uids,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_user_qr_codes(val)
    }

    /// Cancels an outgoing friend request sent to `friend_id` (`/api/friend/undo`).
    pub async fn undo_friend_request(&self, friend_id: &str) -> Result<()> {
        if friend_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing friend_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/undo");
        let params = serde_json::json!({
            "fid": friend_id,
        });
        let _ = self.post_encrypted_value(&url_str, &params, &[]).await?;
        Ok(())
    }

    /// Blocks a user (`uid`) from interacting with this account (`/api/friend/block`).
    pub async fn block_user(&self, uid: &str) -> Result<()> {
        self.set_user_block_state(uid, true).await
    }

    /// Unblocks a previously blocked user (`uid`) (`/api/friend/unblock`).
    pub async fn unblock_user(&self, uid: &str) -> Result<()> {
        self.set_user_block_state(uid, false).await
    }

    async fn set_user_block_state(&self, uid: &str, block: bool) -> Result<()> {
        let fid = uid.strip_prefix('g').unwrap_or(uid).trim();
        if fid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing user uid".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let path = if block {
            "/api/friend/block"
        } else {
            "/api/friend/unblock"
        };
        let url_str = format!("{base}{path}");
        let params = serde_json::json!({
            "fid": fid,
            "imei": self.imei(),
        });
        let _ = self.post_encrypted_value(&url_str, &params, &[]).await?;
        Ok(())
    }

    /// Lists paginated contact aliases (`/api/alias/list/v2`).
    pub async fn list_aliases(&self, page: u32, count: u32) -> Result<AliasListResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().alias, "alias")?;
        let url_str = format!("{base}/api/alias/list/v2");
        let params = serde_json::json!({
            "page": page,
            "count": count,
            "src": -1,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(AliasListResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Sets or updates a friend's custom alias (`/api/alias/update`).
    pub async fn update_alias(&self, friend_id: &str, alias: &str) -> Result<StatusResponse> {
        let fid = friend_id.trim();
        if fid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing friend_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().alias, "alias")?;
        let url_str = format!("{base}/api/alias/update");
        let params = serde_json::json!({
            "friendId": fid,
            "alias": alias,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Removes a custom alias for `friend_id` (`/api/alias/remove`).
    pub async fn remove_alias(&self, friend_id: &str) -> Result<StatusResponse> {
        let fid = friend_id.trim();
        if fid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing friend_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().alias, "alias")?;
        let url_str = format!("{base}/api/alias/remove");
        let params = serde_json::json!({
            "friendId": fid,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Lists blocked users (`/api/friend/blocklistv2`).
    pub async fn get_blocked_users(&self, page: u32, count: u32) -> Result<BlockedUsersResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/blocklistv2");
        let params = serde_json::json!({
            "page": page.max(1),
            "count": count.clamp(1, 50),
            "avatar": 75,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(BlockedUsersResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Lists common groups shared with each user in `friend_ids` (`/api/friend/group/related`).
    pub async fn get_common_groups(&self, friend_ids: &[&str]) -> Result<Vec<CommonGroupsEntry>> {
        if friend_ids.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing friend_ids".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/group/related");
        let params = serde_json::json!({
            "friend_ids": serde_json::to_string(friend_ids)?,
            "imei": self.imei(),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_common_groups(val)
    }

    /// Updates the authenticated account's display name, gender, and optional `"YYYY-MM-DD"` birth date (`/api/social/profile/update`).
    pub async fn update_self_profile(
        &self,
        name: &str,
        gender: i32,
        dob_ymd: Option<&str>,
    ) -> Result<StatusResponse> {
        let params = build_update_profile_params(name, gender, dob_ymd, self.language())?;
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/update");
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Uploads and sets the authenticated user's profile avatar (`/api/profile/upavatar`).
    pub async fn upload_self_avatar(
        &self,
        image_bytes: &[u8],
        filename: &str,
        avatar_size: u16,
    ) -> Result<serde_json::Value> {
        if image_bytes.is_empty() || filename.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing image_bytes or filename for upload_self_avatar".into(),
            ));
        }
        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = format!("{file_base}/api/profile/upavatar");
        let client_id = Utc::now().timestamp_millis();
        let params = serde_json::json!({
            "avatarSize": avatar_size,
            "clientId": client_id,
            "language": self.language(),
        });
        let enc = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let url = self
            .http
            .make_url(&url_str, &[("params", enc.as_str())], true)?;
        let mime = crate::api::image_mime_for_filename(filename);
        let part = Part::bytes(image_bytes.to_vec())
            .file_name(filename.to_string())
            .mime_str(mime)
            .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
        let form = Form::new().part("fileContent", part);
        let resp = self.http.post_multipart(url, form, None).await?;
        self.http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await
    }

    /// Fetches account privacy & behavior settings (`https://wpa.chat.zalo.me/api/setting/me`).
    pub async fn get_account_settings(&self) -> Result<AccountSettings> {
        let val = self
            .get_plain_value("https://wpa.chat.zalo.me/api/setting/me")
            .await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(AccountSettings::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Updates account privacy & behavior settings (`https://wpa.chat.zalo.me/api/setting/update`).
    pub async fn update_account_settings(
        &self,
        settings: &serde_json::Value,
    ) -> Result<StatusResponse> {
        if !settings.is_object() {
            return Err(ZaloError::InvalidArgument(
                "Account settings payload must be a JSON object".into(),
            ));
        }
        let val = self
            .get_encrypted_value("https://wpa.chat.zalo.me/api/setting/update", settings, &[])
            .await?;
        parse_status_response(val)
    }

    /// Updates the authenticated user's profile interface language (`GET /api/social/profile/updatelang`).
    pub async fn update_profile_language(&self, lang: &str) -> Result<StatusResponse> {
        let clean_lang = lang.trim();
        if clean_lang.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Language cannot be empty".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/updatelang");
        let params = serde_json::json!({
            "language": clean_lang,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Marks the contacts tab as read up to timestamp `ts` (`POST /api/friend/read-contact-tab`).
    pub async fn mark_contact_tab_read(&self, ts: i64) -> Result<StatusResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/read-contact-tab");
        let params = serde_json::json!({
            "ts": ts,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Fetches the last-read timestamp for the contacts tab (`GET /api/friend/last-read-contact-tab`).
    pub async fn get_last_read_contact_tab(&self) -> Result<i64> {
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/last-read-contact-tab");
        let val = self.get_plain_value(&url_str).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(0);
        };
        if let Some(ts_val) = parsed.get("ts") {
            return match ts_val {
                serde_json::Value::Number(n) => Ok(n.as_i64().unwrap_or(0)),
                serde_json::Value::String(s) => Ok(s.trim().parse::<i64>().unwrap_or(0)),
                _ => Ok(0),
            };
        }
        Ok(0)
    }

    /// Updates the authenticated account's bio/status text (`/api/social/profile/status`).
    pub async fn update_self_status(&self, status: &str) -> Result<StatusResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/status");
        let params = build_update_self_status_params(status);
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Looks up a user profile by Zalo username (`/api/friend/search/by-user-name`).
    pub async fn search_user_by_username(&self, username: &str) -> Result<Option<FindUserResult>> {
        let trimmed = username.trim();
        if trimmed.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing username".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/search/by-user-name");
        let params = build_search_user_by_username_params(trimmed);
        match self.get_encrypted_value(&url_str, &params, &[]).await {
            Ok(val) => {
                let Some(parsed) = parse_value_if_json_str(val)? else {
                    return Ok(None);
                };
                if parsed.as_object().is_some_and(|m| m.is_empty()) {
                    return Ok(None);
                }
                Ok(Some(serde_json::from_value(parsed)?))
            }
            Err(ZaloError::Api {
                code: Some(216), ..
            }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Submits a user/profile abuse report (`POST /api/report/abuse-v2` multipart form `params`).
    pub async fn report_abuse(
        &self,
        target_id: &str,
        reason: i32,
        content: &str,
        msg_list_json: Option<&str>,
    ) -> Result<StatusResponse> {
        let clean_target = target_id.trim();
        if clean_target.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing target_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/report/abuse-v2");
        let url = self.http.make_url(&url_str, &[], true)?;
        let params = build_report_abuse_params(clean_target, reason, content, msg_list_json);
        let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let encoded_param: String =
            url::form_urlencoded::byte_serialize(encrypted.as_bytes()).collect();
        let form = Form::new().text("params", encoded_param);
        let resp = self.http.post_multipart(url, form, None).await?;
        let val = self
            .http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await?;
        parse_status_response(val)
    }

    /// Lists paginated historical profile avatars (`/api/social/avatar-list`).
    pub async fn get_avatar_list(
        &self,
        page: i32,
        count: i32,
        photo_id: Option<&str>,
    ) -> Result<AvatarListResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/avatar-list");
        let params = build_avatar_list_params(page, count, photo_id);
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(AvatarListResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Reuses an existing historical avatar photo as the current avatar (`/api/social/reuse-avatar`).
    pub async fn reuse_avatar(&self, photo_id: &str, post_social: bool) -> Result<StatusResponse> {
        let clean_photo_id = photo_id.trim();
        if clean_photo_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing photo_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/reuse-avatar");
        let params = serde_json::json!({
            "photoId": clean_photo_id,
            "isPostSocial": if post_social { 1 } else { 0 },
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Deletes one or more historical avatar photos (`/api/social/del-avatars`).
    pub async fn delete_avatars(&self, photo_ids: &[&str]) -> Result<StatusResponse> {
        let params = build_delete_avatars_params(photo_ids)?;
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/del-avatars");
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Fetches close-friend user IDs (`/api/social/friend/getclosedfriends`).
    pub async fn get_close_friends(&self) -> Result<Vec<String>> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/friend/getclosedfriends");
        let val = self.get_plain_value(&url_str).await?;
        parse_close_friends(val)
    }

    /// Adds or removes a user from the close friends list (`/api/friend/closefr/update`).
    pub async fn set_close_friend(&self, uid: &str, is_close: bool) -> Result<StatusResponse> {
        let clean_uid = uid.trim();
        if clean_uid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing uid".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/closefr/update");
        let params = build_set_close_friend_params(clean_uid, is_close);
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Lists trusted/linked companion devices (`/api/devices/linked` on `aext`).
    pub async fn get_linked_devices(&self) -> Result<LinkedDevicesResponse> {
        let base = self
            .service_map()
            .aext
            .first()
            .map(String::as_str)
            .unwrap_or("https://aextra-wpa.chat.zalo.me");
        let url_str = format!("{base}/api/devices/linked");
        let params = serde_json::json!({
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_linked_devices_response(val)
    }

    async fn set_oa_blocked_state(&self, oaid: &str, block: bool) -> Result<StatusResponse> {
        let clean_oaid = oaid.trim();
        if clean_oaid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing oaid".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let suffix = if block { "block" } else { "unblock" };
        let url_str = format!("{base}/api/social/oa/{suffix}");
        let params = serde_json::json!({
            "oaid": clean_oaid,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Blocks notifications/messages from an Official Account (`/api/social/oa/block`).
    pub async fn block_oa(&self, oaid: &str) -> Result<StatusResponse> {
        self.set_oa_blocked_state(oaid, true).await
    }

    /// Unblocks an Official Account (`/api/social/oa/unblock`).
    pub async fn unblock_oa(&self, oaid: &str) -> Result<StatusResponse> {
        self.set_oa_blocked_state(oaid, false).await
    }

    /// Checks whether the authenticated account currently has a password set (`/api/update/checkHasPassword`).
    pub async fn check_has_password(&self) -> Result<bool> {
        self.check_has_password_with_base(crate::auth::DEFAULT_AUTH_BASE)
            .await
    }

    async fn check_has_password_with_base(&self, auth_base: &str) -> Result<bool> {
        let base = auth_base.trim_end_matches('/');
        let api_ver = self.http.api_version();
        let api_type_str = api_ver.api_type.to_string();
        let client_ver_str = api_ver.api_version.to_string();
        let mut sign_params = BTreeMap::new();
        sign_params.insert("type".to_string(), api_type_str.clone());
        sign_params.insert("client_version".to_string(), client_ver_str.clone());
        let signkey = crypto::get_sign_key("checkhaspassword", &sign_params);
        let url_str = format!("{base}/api/update/checkHasPassword");
        let url = self.http.make_url(
            &url_str,
            &[
                ("type", api_type_str.as_str()),
                ("client_version", client_ver_str.as_str()),
                ("signkey", signkey.as_str()),
            ],
            false,
        )?;
        let resp = self.http.get(url, None).await?;
        let val = self
            .http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await?;
        parse_has_password(val)
    }

    /// Sets or updates the account password (`/api/update/password`).
    ///
    /// Pass an empty string for `current_pw` when setting a password for the first time.
    pub async fn update_account_password(
        &self,
        current_pw: &str,
        new_pw: &str,
    ) -> Result<StatusResponse> {
        self.update_account_password_with_base(
            crate::auth::DEFAULT_AUTH_BASE,
            current_pw,
            new_pw,
        )
        .await
    }

    async fn update_account_password_with_base(
        &self,
        auth_base: &str,
        current_pw: &str,
        new_pw: &str,
    ) -> Result<StatusResponse> {
        if new_pw.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing new_pw".into()));
        }
        let base = auth_base.trim_end_matches('/');
        let cur_enc = if current_pw.is_empty() {
            String::new()
        } else {
            crypto::encode_aes(self.secret_key(), current_pw)?
        };
        let new_enc = crypto::encode_aes(self.secret_key(), new_pw)?;
        let api_ver = self.http.api_version();
        let api_type_str = api_ver.api_type.to_string();
        let client_ver_str = api_ver.api_version.to_string();
        let comp_name = if self.session.computer_name.trim().is_empty() {
            crate::version::desktop_computer_name()
        } else {
            self.session.computer_name.trim().to_string()
        };
        let mut sign_params = BTreeMap::new();
        sign_params.insert("type".to_string(), api_type_str.clone());
        sign_params.insert("client_version".to_string(), client_ver_str.clone());
        sign_params.insert("imei".to_string(), self.imei().to_string());
        sign_params.insert("computer_name".to_string(), comp_name.clone());
        sign_params.insert("curpassw".to_string(), cur_enc.clone());
        sign_params.insert("newpassw".to_string(), new_enc.clone());
        sign_params.insert("re_newpassw".to_string(), new_enc.clone());
        sign_params.insert("language".to_string(), self.language().to_string());
        let signkey = crypto::get_sign_key("password", &sign_params);
        let url_str = format!("{base}/api/update/password");
        let url = self.http.make_url(
            &url_str,
            &[
                ("type", api_type_str.as_str()),
                ("client_version", client_ver_str.as_str()),
                ("imei", self.imei()),
                ("computer_name", comp_name.as_str()),
                ("curpassw", cur_enc.as_str()),
                ("newpassw", new_enc.as_str()),
                ("re_newpassw", new_enc.as_str()),
                ("language", self.language()),
                ("signkey", signkey.as_str()),
            ],
            false,
        )?;
        let resp = self.http.get(url, None).await?;
        let val = self
            .http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await?;
        parse_status_response(val)
    }

    /// Enables (`true`) or disables (`false`) two-factor authentication (`/api/update/setting/2FA`).
    pub async fn update_tfa_setting(&self, enabled: bool) -> Result<StatusResponse> {
        self.update_tfa_setting_with_base(crate::auth::DEFAULT_AUTH_BASE, enabled)
            .await
    }

    async fn update_tfa_setting_with_base(
        &self,
        auth_base: &str,
        enabled: bool,
    ) -> Result<StatusResponse> {
        let base = auth_base.trim_end_matches('/');
        let url_str = format!("{base}/api/update/setting/2FA");
        let params = build_update_tfa_params(enabled, self.imei(), self.language());
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Checks for available Zalo Desktop client updates (`/api/login/chkUpdate`).
    pub async fn check_client_update(&self) -> Result<ClientUpdateInfo> {
        crate::auth::check_client_update_request(&self.http, self.imei()).await
    }

    /// Marks incoming friend requests / recommendations as read (`/api/friend/recommendsv2/read-requests`).
    pub async fn mark_friend_requests_read(&self, uids_seen: &[String]) -> Result<()> {
        if uids_seen.is_empty() {
            return Ok(());
        }
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/recommendsv2/read-requests");
        let params = serde_json::json!({
            "uids_seen": uids_seen,
        });
        let _ = self.post_encrypted_value(&url_str, &params, &[]).await?;
        Ok(())
    }

    /// Fetches emoji status resource configuration (`/api/v1/emoji-status/resource-config`).
    pub async fn get_emoji_status_config(
        &self,
        version: i64,
    ) -> Result<Vec<EmojiStatusConfigItem>> {
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().emoji_stt, "emoji_stt")?;
        let url_str = format!("{base}/api/v1/emoji-status/resource-config");
        let params = serde_json::json!({
            "version": version,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_emoji_status_config(val)
    }

    /// Fetches friends' active emoji statuses (`/api/v1/emoji-status/friends`).
    pub async fn get_friends_emoji_status(
        &self,
        version: i64,
        from_uid: &str,
        max_id: i64,
        page: u32,
    ) -> Result<EmojiStatusFriendsResponse> {
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().emoji_stt, "emoji_stt")?;
        let url_str = format!("{base}/api/v1/emoji-status/friends");
        let params = serde_json::json!({
            "version": version,
            "fromUid": from_uid,
            "maxEmojiStatusId": max_id,
            "page": page,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_emoji_status_friends_response(val)
    }

    /// Batch-fetches enterprise profile records in chunks of 50 (`POST /api/enterprise/profiles`).
    pub async fn get_enterprise_profiles(
        &self,
        uids: &[String],
    ) -> Result<HashMap<String, serde_json::Value>> {
        let clean_uids: Vec<&str> = uids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        if clean_uids.is_empty() {
            return Ok(HashMap::new());
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/enterprise/profiles");
        let mut out = HashMap::new();
        for chunk in clean_uids.chunks(50) {
            let params = serde_json::json!({ "uids": chunk });
            let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
            merge_enterprise_profiles(val, &mut out)?;
        }
        Ok(out)
    }

    /// Fetches full-resolution avatar URLs for `fid` (`/api/social/profile/avatar`).
    pub async fn get_full_avatar(&self, fid: &str) -> Result<FullAvatarInfo> {
        let clean_fid = fid.trim();
        if clean_fid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing fid".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/avatar");
        let params = build_full_avatar_params(clean_fid, self.imei());
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_full_avatar(val)
    }

    /// Fetches extra profile photos and shared group IDs for `profile_id` (`/api/social/profile/extra`).
    pub async fn get_profile_extra(&self, profile_id: &str) -> Result<ProfileExtraInfo> {
        let clean_profile_id = profile_id.trim();
        if clean_profile_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing profile_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/extra");
        let params = build_profile_extra_params(clean_profile_id, self.imei());
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_profile_extra(val)
    }

    /// Fetches bidirectional friend request state with `fid` (`/api/friend/reqstatus`).
    pub async fn get_friend_request_status(&self, fid: &str) -> Result<FriendRequestStatus> {
        let clean_fid = fid.trim();
        if clean_fid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing fid".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().friend, "friend")?;
        let url_str = format!("{base}/api/friend/reqstatus");
        let params = serde_json::json!({
            "fid": clean_fid,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_friend_request_status(val)
    }

    /// Fetches account trust/safety rank for `profile_id` (`/api/social/profile/getrank`).
    pub async fn get_profile_rank(&self, profile_id: &str) -> Result<ProfileRankInfo> {
        let clean_id = profile_id.trim();
        if clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing profile_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/getrank");
        let params = serde_json::json!({
            "profile_id": clean_id,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_profile_rank(val)
    }

    /// Fetches business profile details for user ID `fid` (`POST /api/social/friend/get-bizacc`).
    pub async fn get_biz_profile_info(&self, fid: &str) -> Result<Option<BizProfileInfo>> {
        let params = build_biz_profile_params(fid)?;
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/friend/get-bizacc");
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_biz_profile_response(val)
    }

    /// Updates the authenticated account's mode (`GET /api/social/profile/mode`).
    pub async fn update_user_mode(&self, mode: i32) -> Result<()> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/profile/mode");
        let params = build_update_user_mode_params(mode);
        let _ = self.get_encrypted_value(&url_str, &params, &[]).await?;
        Ok(())
    }

    /// Batch-encrypts noise user IDs into global IDs in chunks of 50 (`GET /api/gid/encrypt`).
    pub async fn encrypt_global_noise_ids(
        &self,
        noise_uids: &[String],
    ) -> Result<HashMap<String, String>> {
        let clean_uids: Vec<&str> = noise_uids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        if clean_uids.is_empty() {
            return Ok(HashMap::new());
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/gid/encrypt");
        let mut out = HashMap::new();
        let mut succeeded_chunks = 0usize;
        let mut first_err: Option<ZaloError> = None;
        for chunk in clean_uids.chunks(GID_CHUNK_SIZE) {
            let params = build_encrypt_global_noise_ids_params(chunk);
            let result = match self.get_encrypted_value(&url_str, &params, &[]).await {
                Ok(val) => Ok(val),
                Err(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    self.get_encrypted_value(&url_str, &params, &[]).await
                }
            };
            match result {
                Ok(val) => {
                    merge_gid_map(val, &mut out)?;
                    succeeded_chunks += 1;
                }
                Err(err) => {
                    tracing::warn!(
                        chunk_len = chunk.len(),
                        error = %err,
                        "Failed to encrypt global noise ID chunk"
                    );
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
        if succeeded_chunks == 0
            && let Some(err) = first_err
        {
            return Err(err);
        }
        Ok(out)
    }

    /// Batch-decrypts global user IDs into noise IDs in chunks of 50 (`GET /api/gid/decrypt`).
    pub async fn decrypt_global_noise_ids(
        &self,
        global_uids: &[String],
    ) -> Result<HashMap<String, String>> {
        let clean_uids: Vec<&str> = global_uids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        if clean_uids.is_empty() {
            return Ok(HashMap::new());
        }
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/gid/decrypt");
        let mut out = HashMap::new();
        let mut succeeded_chunks = 0usize;
        let mut first_err: Option<ZaloError> = None;
        for chunk in clean_uids.chunks(GID_CHUNK_SIZE) {
            let params = build_decrypt_global_noise_ids_params(chunk)?;
            let result = match self.get_encrypted_value(&url_str, &params, &[]).await {
                Ok(val) => Ok(val),
                Err(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                    self.get_encrypted_value(&url_str, &params, &[]).await
                }
            };
            match result {
                Ok(val) => {
                    merge_gid_map(val, &mut out)?;
                    succeeded_chunks += 1;
                }
                Err(err) => {
                    tracing::warn!(
                        chunk_len = chunk.len(),
                        error = %err,
                        "Failed to decrypt global noise ID chunk"
                    );
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
        if succeeded_chunks == 0
            && let Some(err) = first_err
        {
            return Err(err);
        }
        Ok(out)
    }
}

fn build_update_self_status_params(status: &str) -> serde_json::Value {
    serde_json::json!({ "status": status })
}

fn build_search_user_by_username_params(username: &str) -> serde_json::Value {
    serde_json::json!({
        "user_name": username,
        "avatar_size": 240,
    })
}

fn normalize_phone_number(phone_number: &str, language: &str) -> Result<String> {
    let cleaned: String = phone_number
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '.' | '(' | ')'))
        .collect();
    let stripped = cleaned.strip_prefix('+').unwrap_or(&cleaned);
    if stripped.is_empty() {
        return Err(ZaloError::InvalidArgument("Missing phone_number".into()));
    }
    if let Some(rest) = stripped.strip_prefix('0')
        && language == "vi"
    {
        Ok(format!("84{rest}"))
    } else {
        Ok(stripped.to_string())
    }
}

fn build_update_profile_params(
    name: &str,
    gender: i32,
    dob_ymd: Option<&str>,
    language: &str,
) -> Result<serde_json::Value> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err(ZaloError::InvalidArgument("Missing profile name".into()));
    }
    let mut params = serde_json::Map::new();
    params.insert("name".into(), serde_json::json!(trimmed_name));
    if gender >= 0 {
        params.insert("gender".into(), serde_json::json!(gender));
    }
    if let Some(raw_dob) = dob_ymd.map(str::trim).filter(|s| !s.is_empty()) {
        NaiveDate::parse_from_str(raw_dob, "%Y-%m-%d").map_err(|_| {
            ZaloError::InvalidArgument(format!("Invalid dob_ymd date (expected YYYY-MM-DD): {raw_dob}"))
        })?;
        params.insert("dob".into(), serde_json::json!(raw_dob));
    }
    params.insert("language".into(), serde_json::json!(language));
    Ok(serde_json::Value::Object(params))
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

fn parse_status_response(val: serde_json::Value) -> Result<StatusResponse> {
    let parsed = match val {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
                return Ok(StatusResponse::default());
            }
            match serde_json::from_str::<serde_json::Value>(trimmed) {
                Ok(v) => v,
                Err(_) => return Ok(StatusResponse::default()),
            }
        }
        other => other,
    };

    match parsed {
        serde_json::Value::Object(map) => {
            if let Some(code) = map
                .get("error_code")
                .or_else(|| map.get("errorCode"))
                .and_then(|v| match v {
                    serde_json::Value::Number(n) => n.as_i64(),
                    serde_json::Value::String(s) => s.trim().parse::<i64>().ok(),
                    _ => None,
                })
                && code != 0
            {
                let message = map
                    .get("error_message")
                    .or_else(|| map.get("errorMessage"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                return Err(ZaloError::api(Some(code), message));
            }
            Ok(serde_json::from_value(serde_json::Value::Object(map)).unwrap_or_default())
        }
        serde_json::Value::Number(n) => {
            if let Some(status) = n.as_i64() {
                Ok(StatusResponse {
                    status: status as i32,
                })
            } else {
                Ok(StatusResponse::default())
            }
        }
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Array(_)
        | serde_json::Value::String(_) => Ok(StatusResponse::default()),
    }
}

fn parse_user_qr_codes(val: serde_json::Value) -> Result<HashMap<String, String>> {
    let Some(mut parsed) = parse_value_if_json_str(val)? else {
        return Ok(HashMap::new());
    };
    if parsed
        .as_object()
        .is_some_and(|m| m.len() == 1 && m.contains_key("data"))
        && let Some(inner) = parsed.get("data").cloned()
        && let Some(unwrapped) = parse_value_if_json_str(inner)?
    {
        parsed = unwrapped;
    }
    let Some(map) = parsed.as_object() else {
        return Ok(HashMap::new());
    };
    let mut out = HashMap::with_capacity(map.len());
    for (uid, entry) in map {
        let url_opt = match entry {
            serde_json::Value::String(s) => {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            serde_json::Value::Object(obj) => ["url", "qrUrl", "qr_url", "qrCodeUrl", "qr"]
                .iter()
                .find_map(|k| obj.get(*k).and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            _ => None,
        };
        if let Some(qr_url) = url_opt {
            out.insert(uid.clone(), qr_url);
        }
    }
    Ok(out)
}

fn parse_common_groups(val: serde_json::Value) -> Result<Vec<CommonGroupsEntry>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(Vec::new());
    };
    let map_val = parsed.get("groupRelateds").unwrap_or(&parsed);
    let Some(map) = map_val.as_object() else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::with_capacity(map.len());
    for (uid, raw_groups) in map {
        let group_ids = match raw_groups.as_array() {
            Some(arr) => arr
                .iter()
                .map(val_to_string)
                .filter(|s| !s.is_empty())
                .collect(),
            None => Vec::new(),
        };
        entries.push(CommonGroupsEntry {
            user_id: uid.clone(),
            group_ids,
        });
    }
    Ok(entries)
}

fn parse_recommended_friends(val: &serde_json::Value) -> Vec<RecommendedFriendItem> {
    let Some(items) = val
        .get("recommItems")
        .and_then(|v| v.as_array())
        .or_else(|| val.as_array())
    else {
        return Vec::new();
    };

    items
        .iter()
        .filter_map(parse_recommended_friend_item)
        .collect()
}

fn parse_recommended_friend_item(item: &serde_json::Value) -> Option<RecommendedFriendItem> {
    if !item.is_object() {
        return None;
    }

    let data_info_owned = parse_json_obj_or_str(item.get("dataInfo"));
    let data_info = data_info_owned.as_ref();

    let profile_sources = [data_info, Some(item)];
    let user_id = pick_non_empty_string(&profile_sources, &["userId", "user_id", "uid"]);
    if user_id.is_empty() {
        return None;
    }

    let display_name =
        pick_non_empty_string(&profile_sources, &["displayName", "display_name", "dName"]);
    let zalo_name = pick_non_empty_string(&profile_sources, &["zaloName", "zalo_name"]);
    let avatar = pick_non_empty_string(&profile_sources, &["avatar"]);

    let meta_sources = [Some(item), data_info];
    let recomm_type = pick_i64(&meta_sources, &["recommType", "recomm_type"]) as i32;
    let recomm_src = pick_i64(&meta_sources, &["recommSrc", "recomm_src"]) as i32;

    let di_recomm = data_info.and_then(|d| parse_json_obj_or_str(d.get("recommInfo")));
    let di_freq = data_info.and_then(|d| parse_json_obj_or_str(d.get("fReqInfo")));
    let out_recomm = parse_json_obj_or_str(item.get("recommInfo"));
    let out_freq = parse_json_obj_or_str(item.get("fReqInfo"));
    let info_sources = [
        di_recomm.as_ref(),
        di_freq.as_ref(),
        out_recomm.as_ref(),
        out_freq.as_ref(),
        data_info,
        Some(item),
    ];

    let message = pick_non_empty_string(&info_sources, &["message", "msg"]);
    let time = pick_i64(&info_sources, &["time"]);
    let recomm_time_sources = [
        Some(item),
        data_info,
        di_recomm.as_ref(),
        di_freq.as_ref(),
        out_recomm.as_ref(),
        out_freq.as_ref(),
    ];
    let recomm_time = pick_i64(
        &recomm_time_sources,
        &["recommTime", "recomm_time", "friendRequestFetchTime"],
    );

    let is_seen = pick_bool(&recomm_time_sources, &["isSeen", "seen", "is_seen"]);

    Some(RecommendedFriendItem {
        user_id,
        display_name,
        zalo_name,
        avatar,
        recomm_type,
        recomm_time,
        recomm_src,
        message,
        time,
        is_seen,
    })
}

fn extract_emoji_config_array(val: &serde_json::Value) -> Option<&Vec<serde_json::Value>> {
    match val {
        serde_json::Value::Array(arr) => Some(arr),
        serde_json::Value::Object(map) => ["items", "configs", "resources", "emojis", "data"]
            .iter()
            .find_map(|k| map.get(*k).and_then(|v| v.as_array())),
        _ => None,
    }
}

fn parse_emoji_status_config(val: serde_json::Value) -> Result<Vec<EmojiStatusConfigItem>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(Vec::new());
    };
    let nested_data = parse_json_obj_or_str(parsed.get("data"));
    let nested_config = parse_json_obj_or_str(parsed.get("config"));
    let arr_opt = extract_emoji_config_array(&parsed)
        .or_else(|| nested_data.as_ref().and_then(extract_emoji_config_array))
        .or_else(|| nested_config.as_ref().and_then(extract_emoji_config_array));
    let Some(arr) = arr_opt else {
        return Ok(Vec::new());
    };
    Ok(arr
        .iter()
        .filter(|v| v.is_object())
        .filter_map(|v| serde_json::from_value::<EmojiStatusConfigItem>(v.clone()).ok())
        .collect())
}

fn parse_emoji_status_friends_response(
    val: serde_json::Value,
) -> Result<EmojiStatusFriendsResponse> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(EmojiStatusFriendsResponse::default());
    };
    let root = match parsed.get("data") {
        Some(inner) if inner.is_object() => inner.clone(),
        _ => parsed,
    };
    Ok(serde_json::from_value(root)?)
}

fn parse_json_obj_or_str(val: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    match val? {
        v @ serde_json::Value::Object(_) => Some(v.clone()),
        serde_json::Value::String(s) if !s.trim().is_empty() => {
            serde_json::from_str::<serde_json::Value>(s)
                .ok()
                .filter(|v| v.is_object())
        }
        _ => None,
    }
}

fn val_to_string(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn val_to_i64(val: &serde_json::Value) -> Option<i64> {
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(b) => Some(i64::from(*b)),
        serde_json::Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| n.as_f64().map(|f| f as i64)),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed
                    .parse::<i64>()
                    .ok()
                    .or_else(|| trimmed.parse::<f64>().ok().map(|f| f as i64))
            }
        }
        _ => None,
    }
}

fn pick_non_empty_string(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> String {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(val) = src.get(*key) {
                let s = val_to_string(val);
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    String::new()
}

fn pick_i64(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> i64 {
    let mut fallback = None;
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(parsed) = src.get(*key).and_then(val_to_i64) {
                if parsed != 0 {
                    return parsed;
                }
                if fallback.is_none() {
                    fallback = Some(parsed);
                }
            }
        }
    }
    fallback.unwrap_or(0)
}

fn val_to_bool(val: &serde_json::Value) -> Option<bool> {
    match val {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::Number(n) => Some(n.as_i64().unwrap_or(0) != 0),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed == "1" || trimmed.eq_ignore_ascii_case("true"))
            }
        }
        _ => None,
    }
}

fn pick_bool(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> bool {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(b) = src.get(*key).and_then(val_to_bool) {
                return b;
            }
        }
    }
    false
}

fn build_report_abuse_params(
    target_id: &str,
    reason: i32,
    content: &str,
    msg_list_json: Option<&str>,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("idTo".into(), serde_json::json!(target_id));
    map.insert("objId".into(), serde_json::json!("person.profile"));
    map.insert("reason".into(), serde_json::json!(reason.to_string()));
    map.insert("content".into(), serde_json::json!(content));
    if let Some(msg_list) = msg_list_json
        && !msg_list.trim().is_empty()
    {
        map.insert("msgList".into(), serde_json::json!(msg_list));
    }
    serde_json::Value::Object(map)
}

fn build_avatar_list_params(page: i32, count: i32, photo_id: Option<&str>) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("page".into(), serde_json::json!(page));
    map.insert("albumId".into(), serde_json::json!("0"));
    map.insert("count".into(), serde_json::json!(count));
    if let Some(pid) = photo_id
        && !pid.trim().is_empty()
    {
        map.insert("photoId".into(), serde_json::json!(pid.trim()));
    }
    serde_json::Value::Object(map)
}

fn build_delete_avatars_params(photo_ids: &[&str]) -> Result<serde_json::Value> {
    let items: Vec<serde_json::Value> = photo_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| serde_json::json!({ "photoId": s }))
        .collect();
    if items.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing photo_ids for delete_avatars".into(),
        ));
    }
    Ok(serde_json::json!({
        "delPhotos": serde_json::Value::Array(items).to_string(),
    }))
}

fn build_set_close_friend_params(uid: &str, is_close: bool) -> serde_json::Value {
    serde_json::json!({
        "fids": [uid],
        "action": if is_close { 1 } else { 0 },
    })
}

fn parse_close_friends(val: serde_json::Value) -> Result<Vec<String>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(Vec::new());
    };
    let arr_opt = match &parsed {
        serde_json::Value::Array(arr) => Some(arr),
        serde_json::Value::Object(map) => ["fids", "closeFriends", "closed_friends", "list", "items", "data"]
            .iter()
            .find_map(|k| map.get(*k).and_then(|v| v.as_array())),
        _ => None,
    };
    let Some(arr) = arr_opt else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        match item {
            serde_json::Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_string()),
            serde_json::Value::Number(n) => out.push(n.to_string()),
            serde_json::Value::Object(obj) => {
                let s = ["uid", "userId", "id"]
                    .iter()
                    .find_map(|k| obj.get(*k))
                    .map(val_to_string)
                    .unwrap_or_default();
                if !s.trim().is_empty() {
                    out.push(s.trim().to_string());
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn parse_linked_devices_response(val: serde_json::Value) -> Result<LinkedDevicesResponse> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(LinkedDevicesResponse::default());
    };
    let target = match parsed.get("devices") {
        Some(inner) if inner.is_object() => inner.clone(),
        Some(serde_json::Value::Null) => return Ok(LinkedDevicesResponse::default()),
        _ => parsed,
    };
    Ok(serde_json::from_value(target)?)
}

fn build_update_tfa_params(enabled: bool, imei: &str, language: &str) -> serde_json::Value {
    serde_json::json!({
        "updateType": if enabled { 1 } else { 2 },
        "submitOTP": 0,
        "imei": imei,
        "language": language,
    })
}

fn parse_has_password(val: serde_json::Value) -> Result<bool> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(false);
    };
    let raw = parsed
        .get("has_password")
        .or_else(|| parsed.get("hasPassword"));
    Ok(match raw {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_i64() == Some(1) || n.as_u64() == Some(1),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        }
        _ => false,
    })
}

fn merge_enterprise_profiles(
    val: serde_json::Value,
    out: &mut HashMap<String, serde_json::Value>,
) -> Result<()> {
    let Some(mut parsed) = parse_value_if_json_str(val)? else {
        return Ok(());
    };
    if parsed
        .as_object()
        .is_some_and(|m| m.len() == 1 && (m.contains_key("profiles") || m.contains_key("data")))
        && let Some(inner) = parsed
            .get("profiles")
            .or_else(|| parsed.get("data"))
            .cloned()
        && let Some(unwrapped) = parse_value_if_json_str(inner)?
    {
        parsed = unwrapped;
    }
    match parsed {
        serde_json::Value::Object(map) => {
            for (uid, profile) in map {
                if !profile.is_null() {
                    out.insert(uid, profile);
                }
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                if let Some(uid) = item
                    .as_object()
                    .and_then(|obj| {
                        ["uid", "userId", "user_id", "id"]
                            .iter()
                            .find_map(|k| obj.get(*k))
                    })
                    .map(val_to_string)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    out.insert(uid, item);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

const GID_CHUNK_SIZE: usize = 50;

fn profile_os_code_for_target(target_os: &str) -> &'static str {
    match target_os {
        "windows" => "7",
        "macos" => "6",
        _ => "8",
    }
}

fn profile_os_query_value() -> &'static str {
    profile_os_code_for_target(std::env::consts::OS)
}

fn build_fetch_account_info_params(imei: &str) -> serde_json::Value {
    serde_json::json!({
        "avatar_size": 160,
        "imei": imei,
    })
}

fn build_full_avatar_params(fid: &str, imei: &str) -> serde_json::Value {
    serde_json::json!({
        "fid": fid,
        "imei": imei,
    })
}

fn build_profile_extra_params(profile_id: &str, imei: &str) -> serde_json::Value {
    serde_json::json!({
        "profile_id": profile_id,
        "imei": imei,
    })
}

fn build_biz_profile_params(fid: &str) -> Result<serde_json::Value> {
    let clean_fid = fid.trim();
    if clean_fid.is_empty() {
        return Err(ZaloError::InvalidArgument("Missing fid".into()));
    }
    Ok(serde_json::json!({
        "fid": clean_fid,
    }))
}

fn parse_me_v2_user(val: serde_json::Value) -> Result<User> {
    let parsed = parse_value_if_json_str(val)?.unwrap_or(serde_json::Value::Null);
    let biz_opt = parsed
        .get("biz")
        .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
        .cloned();
    let mut user: User = if let Some(profile) = parsed.get("profile") {
        serde_json::from_value(profile.clone())?
    } else {
        serde_json::from_value(parsed)?
    };
    if let Some(biz_val) = biz_opt {
        match &mut user.biz_pkg {
            Some(serde_json::Value::Object(map)) => {
                map.insert("biz".to_string(), biz_val);
            }
            _ => {
                user.biz_pkg = Some(serde_json::json!({ "biz": biz_val }));
            }
        }
    }
    Ok(user)
}

fn parse_biz_profile_response(val: serde_json::Value) -> Result<Option<BizProfileInfo>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(None);
    };
    Ok(BizProfileInfo::from_pkg_value(&parsed)?)
}

fn build_update_user_mode_params(mode: i32) -> serde_json::Value {
    serde_json::json!({
        "mode": mode,
    })
}

fn build_encrypt_global_noise_ids_params(noise_uids: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "noiseUids": noise_uids,
    })
}

fn build_decrypt_global_noise_ids_params(global_uids: &[&str]) -> Result<serde_json::Value> {
    Ok(serde_json::json!({
        "globalUids": serde_json::to_string(global_uids)?,
    }))
}

fn unwrap_optional_data_wrapper(val: serde_json::Value) -> Result<Option<serde_json::Value>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(None);
    };
    if parsed
        .as_object()
        .is_some_and(|m| m.len() == 1 && m.contains_key("data"))
    {
        let inner = parsed
            .get("data")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        return parse_value_if_json_str(inner);
    }
    Ok(Some(parsed))
}

fn parse_full_avatar(val: serde_json::Value) -> Result<FullAvatarInfo> {
    let Some(parsed) = unwrap_optional_data_wrapper(val)? else {
        return Ok(FullAvatarInfo::default());
    };
    if parsed.as_array().is_some_and(Vec::is_empty) {
        return Ok(FullAvatarInfo::default());
    }
    Ok(serde_json::from_value(parsed)?)
}

fn parse_profile_extra(val: serde_json::Value) -> Result<ProfileExtraInfo> {
    let Some(parsed) = unwrap_optional_data_wrapper(val)? else {
        return Ok(ProfileExtraInfo::default());
    };
    if parsed.as_array().is_some_and(Vec::is_empty) {
        return Ok(ProfileExtraInfo::default());
    }
    let mut info: ProfileExtraInfo = serde_json::from_value(parsed)?;
    info.photos.retain(|s| !s.trim().is_empty());
    info.bk_photos.retain(|s| !s.trim().is_empty());
    info.group_ids.retain(|s| !s.trim().is_empty());
    Ok(info)
}

fn parse_friend_request_status(val: serde_json::Value) -> Result<FriendRequestStatus> {
    let Some(parsed) = unwrap_optional_data_wrapper(val)? else {
        return Ok(FriendRequestStatus::default());
    };
    if parsed.as_array().is_some_and(Vec::is_empty) {
        return Ok(FriendRequestStatus::default());
    }
    Ok(serde_json::from_value(parsed)?)
}

fn parse_profile_rank(val: serde_json::Value) -> Result<ProfileRankInfo> {
    let Some(parsed) = unwrap_optional_data_wrapper(val)? else {
        return Ok(ProfileRankInfo::default());
    };
    if parsed.as_array().is_some_and(Vec::is_empty) {
        return Ok(ProfileRankInfo::default());
    }
    let mut info: ProfileRankInfo = serde_json::from_value(parsed)?;
    info.rank_type = info.rank_type.trim().to_ascii_uppercase();
    Ok(info)
}

fn merge_gid_map(val: serde_json::Value, out: &mut HashMap<String, String>) -> Result<()> {
    let Some(mut parsed) = parse_value_if_json_str(val)? else {
        return Ok(());
    };
    if parsed
        .as_object()
        .is_some_and(|m| m.len() == 1 && m.contains_key("data"))
        && let Some(inner) = parsed.get("data")
    {
        if inner.is_null() {
            return Ok(());
        }
        if let Some(obj) = parse_json_obj_or_str(Some(inner)) {
            parsed = obj;
        }
    }
    let Some(map) = parsed.as_object() else {
        return Ok(());
    };
    out.reserve(map.len());
    for (key, entry) in map {
        let mapped = match entry {
            serde_json::Value::String(s) => {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        if let Some(value) = mapped {
            out.insert(key.clone(), value);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_recommended_friends_from_nested_and_flat_shapes() {
        let payload = serde_json::json!({
            "recommItems": [
                null,
                {
                    "recommType": 2,
                    "recommTime": 1700000150,
                    "recommSrc": "3",
                    "dataInfo": {
                        "userId": 111222,
                        "displayName": "Alice",
                        "zaloName": "alice_z",
                        "avatar": "https://cdn/a.jpg",
                        "recommInfo": {
                            "message": "Xin chao!",
                            "time": "1700000100"
                        }
                    }
                },
                {
                    "dataInfo": {
                        "userId": "333444",
                        "dName": "Bob",
                        "zalo_name": "bob_z",
                        "avatar": "https://cdn/b.jpg",
                        "recommType": 1,
                        "recommSrc": 5,
                        "fReqInfo": {
                            "message": "Ket ban nhe",
                            "time": 1700000200
                        }
                    }
                },
                {
                    "user_id": "555666",
                    "display_name": "Charlie",
                    "zaloName": "charlie_z",
                    "avatar": "https://cdn/c.jpg",
                    "recomm_type": 4,
                    "recomm_src": 7,
                    "recommInfo": {
                        "message": "Outer msg",
                        "time": 1700000300
                    }
                }
            ]
        });

        let items = parse_recommended_friends(&payload);
        assert_eq!(items.len(), 3);

        assert_eq!(items[0].user_id, "111222");
        assert_eq!(items[0].display_name, "Alice");
        assert_eq!(items[0].zalo_name, "alice_z");
        assert_eq!(items[0].recomm_type, 2);
        assert_eq!(items[0].recomm_time, 1_700_000_150);
        assert_eq!(items[0].recomm_src, 3);
        assert_eq!(items[0].message, "Xin chao!");
        assert_eq!(items[0].time, 1_700_000_100);

        assert_eq!(items[1].user_id, "333444");
        assert_eq!(items[1].display_name, "Bob");
        assert_eq!(items[1].recomm_type, 1);
        assert_eq!(items[1].recomm_src, 5);
        assert_eq!(items[1].message, "Ket ban nhe");
        assert_eq!(items[1].time, 1_700_000_200);

        assert_eq!(items[2].user_id, "555666");
        assert_eq!(items[2].display_name, "Charlie");
        assert_eq!(items[2].recomm_type, 4);
        assert_eq!(items[2].recomm_src, 7);
        assert_eq!(items[2].message, "Outer msg");
        assert_eq!(items[2].time, 1_700_000_300);
    }

    #[test]
    fn parses_common_groups_aliases_blocked_and_status_responses() {
        assert_eq!(
            parse_status_response(serde_json::Value::Null).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!("")).unwrap(),
            StatusResponse { status: 0 }
        );

        let common = parse_common_groups(serde_json::json!({
            "groupRelateds": {
                "20002": ["g1", 90002],
                "30003": []
            }
        }))
        .unwrap();
        assert_eq!(common.len(), 2);
        let entry_20002 = common.iter().find(|e| e.user_id == "20002").unwrap();
        assert_eq!(entry_20002.group_ids, vec!["g1".to_string(), "90002".to_string()]);

        let aliases: AliasListResponse = serde_json::from_value(serde_json::json!({
            "items": [
                null,
                { "userId": 20002, "alias": "Team Lead" }
            ],
            "updateTime": "1700000123",
            "hasMore": 1
        }))
        .unwrap();
        assert_eq!(aliases.items.len(), 1);
        assert_eq!(aliases.items[0].user_id, "20002");
        assert_eq!(aliases.items[0].alias, "Team Lead");
        assert!(aliases.has_more);

        let blocked: BlockedUsersResponse = serde_json::from_value(serde_json::json!({
            "version": "7",
            "profiles": [
                { "userId": 50005, "displayName": "Blocked" }
            ],
            "has_more": 0
        }))
        .unwrap();
        assert_eq!(blocked.version, 7);
        assert_eq!(blocked.profiles.len(), 1);
        assert!(!blocked.has_more);

        let settings: AccountSettings = serde_json::from_value(serde_json::json!({
            "archived_chat_status": "1",
            "show_online_status": 0,
            "extra_flag": true
        }))
        .unwrap();
        assert_eq!(settings.archived_chat_status, 1);
        assert_eq!(settings.show_online_status, 0);
        assert_eq!(settings.extra["extra_flag"], serde_json::json!(true));
    }

    #[test]
    fn phone_normalization_and_profile_dob_ymd() {
        assert_eq!(
            normalize_phone_number("(+84) 912-345.678", "vi").unwrap(),
            "84912345678"
        );
        assert_eq!(
            normalize_phone_number("0912 345-678", "vi").unwrap(),
            "84912345678"
        );
        assert_eq!(
            normalize_phone_number("+1 (415) 555-0199", "vi").unwrap(),
            "14155550199"
        );
        assert!(normalize_phone_number(" - . ( ) + ", "vi").is_err());

        let with_dob = build_update_profile_params("Alice", 1, Some("2000-05-10"), "vi").unwrap();
        assert_eq!(with_dob["dob"], "2000-05-10");

        let without_dob = build_update_profile_params("Alice", 1, None, "vi").unwrap();
        assert!(without_dob.get("dob").is_none());

        let blank_dob = build_update_profile_params("Alice", 1, Some("   "), "vi").unwrap();
        assert!(blank_dob.get("dob").is_none());

        assert!(build_update_profile_params("Alice", 1, Some("10/05/2000"), "vi").is_err());
    }

    #[test]
    fn build_update_profile_params_omits_negative_gender() {
        let omitted = build_update_profile_params("Alice", -1, None, "vi").unwrap();
        assert!(omitted.get("gender").is_none());

        let gender_zero = build_update_profile_params("Alice", 0, None, "vi").unwrap();
        assert_eq!(gender_zero["gender"], 0);

        let gender_one = build_update_profile_params("Alice", 1, None, "vi").unwrap();
        assert_eq!(gender_one["gender"], 1);
    }

    #[test]
    fn parses_user_qr_codes_flat_and_nested_shapes() {
        let flat = parse_user_qr_codes(serde_json::json!({
            "10001": "https://qr.zalo.me/10001",
            "20002": { "qrUrl": "https://qr.zalo.me/20002" },
            "30003": { "url": "https://qr.zalo.me/30003" },
            "40004": ""
        }))
        .unwrap();
        assert_eq!(flat.len(), 3);
        assert_eq!(flat["10001"], "https://qr.zalo.me/10001");
        assert_eq!(flat["20002"], "https://qr.zalo.me/20002");
        assert_eq!(flat["30003"], "https://qr.zalo.me/30003");

        let wrapped = parse_user_qr_codes(serde_json::json!({
            "data": "{\"50005\":{\"qr\":\"https://qr.zalo.me/50005\"}}"
        }))
        .unwrap();
        assert_eq!(wrapped.get("50005").map(String::as_str), Some("https://qr.zalo.me/50005"));
        assert!(parse_user_qr_codes(serde_json::Value::Null).unwrap().is_empty());

        let status_params = build_update_self_status_params("Feeling Rustacean");
        assert_eq!(status_params["status"], "Feeling Rustacean");

        let username_params = build_search_user_by_username_params("zalo_dev");
        assert_eq!(username_params["user_name"], "zalo_dev");
        assert_eq!(username_params["avatar_size"], 240);

        assert_eq!(crate::api::image_mime_for_filename("photo.webp"), "image/webp");
        assert_eq!(crate::api::image_mime_for_filename("photo.png"), "image/png");
        assert_eq!(crate::api::image_mime_for_filename("photo.jpeg"), "image/jpeg");
    }

    #[test]
    fn wave1_friend_profile_and_device_helpers() {
        let abuse = build_report_abuse_params(
            "20002",
            3,
            "Spam",
            Some(r#"[{"gmi":"1","msg":"hello"}]"#),
        );
        assert_eq!(abuse["idTo"], "20002");
        assert_eq!(abuse["objId"], "person.profile");
        assert_eq!(abuse["reason"], "3");
        assert_eq!(abuse["content"], "Spam");
        assert!(abuse.get("msgList").is_some());

        let abuse_no_msgs = build_report_abuse_params("20002", 1, "Abuse", None);
        assert!(abuse_no_msgs.get("msgList").is_none());

        let ava_params = build_avatar_list_params(2, 20, Some("p-100"));
        assert_eq!(ava_params["page"], 2);
        assert_eq!(ava_params["albumId"], "0");
        assert_eq!(ava_params["count"], 20);
        assert_eq!(ava_params["photoId"], "p-100");

        let ava_no_pid = build_avatar_list_params(0, 50, None);
        assert!(ava_no_pid.get("photoId").is_none());

        let del_ava = build_delete_avatars_params(&["101", "102"]).unwrap();
        assert_eq!(
            del_ava["delPhotos"],
            r#"[{"photoId":"101"},{"photoId":"102"}]"#
        );

        let close_on = build_set_close_friend_params("20002", true);
        assert_eq!(close_on["fids"], serde_json::json!(["20002"]));
        assert_eq!(close_on["action"], 1);
        let close_off = build_set_close_friend_params("20002", false);
        assert_eq!(close_off["action"], 0);

        let close_list = parse_close_friends(serde_json::json!({
            "fids": ["20002", 30003, { "uid": "40004" }]
        }))
        .unwrap();
        assert_eq!(close_list, vec!["20002", "30003", "40004"]);

        let devices = parse_linked_devices_response(serde_json::json!({
            "devices": {
                "masterId": "10001",
                "encIdentity": "pk1",
                "lastUpdateTs": 1730000000,
                "encSignature": "sig1",
                "companions": [{ "id": "comp-1", "linkId": "link-1", "platform": 2, "status": 1 }]
            }
        }))
        .unwrap();
        assert_eq!(devices.master_id, "10001");
        assert_eq!(devices.companions.len(), 1);
        assert_eq!(devices.companions[0].id, "comp-1");
    }

    #[tokio::test]
    async fn wave1_account_security_endpoints_roundtrip_over_http() {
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
        let captured = std::sync::Arc::new(std::sync::Mutex::new(
            Vec::<(String, HashMap<String, String>)>::new(),
        ));
        let captured_srv = captured.clone();
        let check_pw_count = std::sync::Arc::new(AtomicUsize::new(0));
        let check_pw_srv = check_pw_count.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let key_srv = key_srv.clone();
                let captured_srv = captured_srv.clone();
                let check_pw_srv = check_pw_srv.clone();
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
                            let first_line = hdr_str.lines().next().unwrap_or_default();
                            let path_q = first_line.split_whitespace().nth(1).unwrap_or_default();
                            let parsed_url =
                                url::Url::parse(&format!("http://localhost{path_q}")).unwrap();
                            let path = parsed_url.path().to_string();
                            let query_map: HashMap<String, String> = parsed_url
                                .query_pairs()
                                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                                .collect();
                            captured_srv.lock().unwrap().push((path.clone(), query_map));

                            let payload = match path.as_str() {
                                "/api/update/checkHasPassword" => {
                                    let idx = check_pw_srv.fetch_add(1, Ordering::SeqCst);
                                    if idx == 0 {
                                        let inner = serde_json::json!({
                                            "error_code": 0,
                                            "error_message": "",
                                            "data": { "has_password": 1 }
                                        });
                                        let enc =
                                            crypto::encode_aes(&key_srv, &inner.to_string()).unwrap();
                                        serde_json::json!({
                                            "error_code": 0,
                                            "error_message": "",
                                            "data": enc
                                        })
                                        .to_string()
                                    } else {
                                        serde_json::json!({
                                            "error_code": 0,
                                            "error_message": "",
                                            "data": { "has_password": 0 }
                                        })
                                        .to_string()
                                    }
                                }
                                "/api/update/password" => serde_json::json!({
                                    "error_code": 0,
                                    "error_message": "",
                                    "data": { "status": 0 }
                                })
                                .to_string(),
                                "/api/update/setting/2FA" => {
                                    let inner = serde_json::json!({
                                        "error_code": 0,
                                        "error_message": "",
                                        "data": { "status": 0 }
                                    });
                                    let enc =
                                        crypto::encode_aes(&key_srv, &inner.to_string()).unwrap();
                                    serde_json::json!({
                                        "error_code": 0,
                                        "error_message": "",
                                        "data": enc
                                    })
                                    .to_string()
                                }
                                _ => serde_json::json!({
                                    "error_code": -1,
                                    "error_message": "unexpected path",
                                    "data": ""
                                })
                                .to_string(),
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

        let api_ver = crate::version::ApiVersionInfo::desktop_windows();
        let session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-sec".into(),
            secret_key: key_b64.clone(),
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: api_ver,
            computer_name: "DESKTOP-TEST".into(),
            cookies: Vec::new(),
            login_info: crate::models::LoginInfo::default(),
            server_info: crate::models::ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        let client = ZaloClient::from_session(session).unwrap();
        let base = format!("http://{addr}");

        assert!(client.check_has_password_with_base(&base).await.unwrap());
        assert!(!client.check_has_password_with_base(&base).await.unwrap());
        assert!(
            client
                .update_account_password_with_base(&base, "oldpw", "")
                .await
                .is_err()
        );
        let pw_change = client
            .update_account_password_with_base(&base, "old_pw_1!", "new_pw_2@")
            .await
            .unwrap();
        assert_eq!(pw_change.status, 0);
        let pw_create = client
            .update_account_password_with_base(&base, "", "init_pw_3#")
            .await
            .unwrap();
        assert_eq!(pw_create.status, 0);

        let tfa_on = client.update_tfa_setting_with_base(&base, true).await.unwrap();
        assert_eq!(tfa_on.status, 0);
        let tfa_off = client
            .update_tfa_setting_with_base(&base, false)
            .await
            .unwrap();
        assert_eq!(tfa_off.status, 0);

        let reqs = captured.lock().unwrap();
        let has_pw_q = &reqs
            .iter()
            .find(|(p, _)| p == "/api/update/checkHasPassword")
            .unwrap()
            .1;
        assert!(!has_pw_q.contains_key("zpw_ver"));
        assert_eq!(has_pw_q.get("type").map(String::as_str), Some("24"));
        let mut expected_has_pw_sign = BTreeMap::new();
        expected_has_pw_sign.insert("type".to_string(), api_ver.api_type.to_string());
        expected_has_pw_sign.insert("client_version".to_string(), api_ver.api_version.to_string());
        assert_eq!(
            has_pw_q.get("signkey").map(String::as_str),
            Some(crypto::get_sign_key("checkhaspassword", &expected_has_pw_sign).as_str())
        );

        let pw_reqs: Vec<&HashMap<String, String>> = reqs
            .iter()
            .filter(|(p, _)| p == "/api/update/password")
            .map(|(_, q)| q)
            .collect();
        assert_eq!(pw_reqs.len(), 2);
        let pw1 = pw_reqs[0];
        assert!(!pw1.contains_key("zpw_ver"));
        assert_eq!(
            crypto::decode_aes(&key_b64, pw1.get("curpassw").unwrap()).unwrap(),
            "old_pw_1!"
        );
        assert_eq!(
            crypto::decode_aes(&key_b64, pw1.get("newpassw").unwrap()).unwrap(),
            "new_pw_2@"
        );
        assert_eq!(
            crypto::decode_aes(&key_b64, pw1.get("re_newpassw").unwrap()).unwrap(),
            "new_pw_2@"
        );
        let mut pw1_sign = BTreeMap::new();
        for k in [
            "type",
            "client_version",
            "imei",
            "computer_name",
            "curpassw",
            "newpassw",
            "re_newpassw",
            "language",
        ] {
            pw1_sign.insert(k.to_string(), pw1.get(k).unwrap().clone());
        }
        assert_eq!(
            pw1.get("signkey").map(String::as_str),
            Some(crypto::get_sign_key("password", &pw1_sign).as_str())
        );
        let pw2 = pw_reqs[1];
        assert_eq!(pw2.get("curpassw").map(String::as_str), Some(""));
        assert_eq!(
            crypto::decode_aes(&key_b64, pw2.get("newpassw").unwrap()).unwrap(),
            "init_pw_3#"
        );

        let tfa_reqs: Vec<&HashMap<String, String>> = reqs
            .iter()
            .filter(|(p, _)| p == "/api/update/setting/2FA")
            .map(|(_, q)| q)
            .collect();
        assert_eq!(tfa_reqs.len(), 2);
        let tfa1_params: serde_json::Value = serde_json::from_str(
            &crypto::decode_aes(&key_b64, tfa_reqs[0].get("params").unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(tfa1_params["updateType"], 1);
        assert_eq!(tfa1_params["submitOTP"], 0);
        assert_eq!(tfa1_params["imei"], "imei-sec");
        assert_eq!(tfa1_params["language"], "vi");

        let tfa2_params: serde_json::Value = serde_json::from_str(
            &crypto::decode_aes(&key_b64, tfa_reqs[1].get("params").unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(tfa2_params["updateType"], 2);
        assert_eq!(tfa2_params["submitOTP"], 0);

        srv.abort();
    }

    #[tokio::test]
    async fn emoji_status_and_mark_friend_requests_read_roundtrip_over_http() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        type ReqLog = Vec<(String, String, Option<serde_json::Value>)>;
        let captured: Arc<Mutex<ReqLog>> = Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..3 {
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
                let mut first = header.lines().next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("").to_string();
                let pq = first.next().unwrap_or("").to_string();
                let parsed_url = url::Url::parse(&format!("http://localhost{pq}")).unwrap();
                let path = parsed_url.path().to_string();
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
                let enc_param = parsed_url
                    .query_pairs()
                    .find_map(|(k, v)| (k == "params").then(|| v.into_owned()))
                    .or_else(|| {
                        body.split('&').find_map(|p| {
                            p.strip_prefix("params=").map(|enc| {
                                percent_decode_str(enc).decode_utf8().unwrap().into_owned()
                            })
                        })
                    });
                let decoded_params = enc_param.map(|enc| {
                    let pt = crypto::decode_aes(&key_srv, &enc).unwrap();
                    serde_json::from_str::<serde_json::Value>(&pt).unwrap()
                });
                cap_srv
                    .lock()
                    .unwrap()
                    .push((method.clone(), path.clone(), decoded_params));

                let data_json = match path.as_str() {
                    "/api/v1/emoji-status/resource-config" => serde_json::json!({
                        "items": [{
                            "id": "happy_1",
                            "caption_vi": "Vui vẻ",
                            "caption_en": "Happy",
                            "thumb": "https://cdn/t.png",
                            "full": "https://cdn/f.png",
                            "lottie": "https://cdn/l.json"
                        }]
                    }),
                    "/api/v1/emoji-status/friends" => serde_json::json!({
                        "version": 12,
                        "maxEmojiStatusId": 500,
                        "lastUid": "20002",
                        "loadMore": 1,
                        "emojiStatuses": [{
                            "emojiStatusId": 500,
                            "ownerId": "20002",
                            "emojiId": "happy_1",
                            "caption": "Coffee time",
                            "createdTime": 1700000100,
                            "duration": 3600,
                            "extraData": {}
                        }]
                    }),
                    "/api/friend/recommendsv2/read-requests" => serde_json::json!({ "status": 0 }),
                    other => panic!("unexpected route {method} {other}"),
                };

                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": data_json,
                });
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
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
            imei: "imei-es".into(),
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
        let base = format!("http://{addr}");
        session.login_info.zpw_service_map_v3.emoji_stt = vec![base.clone()];
        session.login_info.zpw_service_map_v3.friend = vec![base];
        let client = ZaloClient::from_session(session).unwrap();

        let cfg = client.get_emoji_status_config(3).await.unwrap();
        assert_eq!(cfg.len(), 1);
        assert_eq!(cfg[0].id, "happy_1");
        assert_eq!(cfg[0].caption_vi, "Vui vẻ");

        let friends_es = client
            .get_friends_emoji_status(12, "20002", 450, 1)
            .await
            .unwrap();
        assert_eq!(friends_es.version, 12);
        assert_eq!(friends_es.max_emoji_status_id, 500);
        assert!(friends_es.load_more);
        assert_eq!(friends_es.emoji_statuses.len(), 1);
        assert_eq!(friends_es.emoji_statuses[0].caption, "Coffee time");

        client
            .mark_friend_requests_read(&["20002".into(), "30003".into()])
            .await
            .unwrap();

        {
            let log = captured.lock().unwrap();
            assert_eq!(log.len(), 3);
            assert_eq!(log[0].0, "GET");
            assert_eq!(log[0].2.as_ref().unwrap()["version"], 3);
            assert_eq!(log[1].2.as_ref().unwrap()["fromUid"], "20002");
            assert_eq!(log[1].2.as_ref().unwrap()["maxEmojiStatusId"], 450);
            assert_eq!(log[1].2.as_ref().unwrap()["page"], 1);
            assert_eq!(log[2].0, "POST");
            assert_eq!(
                log[2].2.as_ref().unwrap()["uids_seen"],
                serde_json::json!(["20002", "30003"])
            );
        }

        let _ = srv.await;
    }

    #[test]
    fn parse_emoji_status_config_handles_nested_shapes_and_recommended_is_seen() {
        let item_json = |id: &str| {
            serde_json::json!({
                "id": id,
                "caption_vi": "Vui",
                "caption_en": "Happy",
                "thumb": "https://cdn/t.png",
                "full": "https://cdn/f.png",
                "lottie": "https://cdn/l.json"
            })
        };

        let from_data_arr = parse_emoji_status_config(serde_json::json!({
            "data": [item_json("e1")]
        }))
        .unwrap();
        assert_eq!(from_data_arr.len(), 1);
        assert_eq!(from_data_arr[0].id, "e1");

        let from_data_items = parse_emoji_status_config(serde_json::json!({
            "data": { "items": [item_json("e2")] }
        }))
        .unwrap();
        assert_eq!(from_data_items.len(), 1);
        assert_eq!(from_data_items[0].id, "e2");

        let from_config_emojis = parse_emoji_status_config(serde_json::json!({
            "config": { "emojis": [item_json("e3")] }
        }))
        .unwrap();
        assert_eq!(from_config_emojis.len(), 1);
        assert_eq!(from_config_emojis[0].id, "e3");

        let from_top_emojis = parse_emoji_status_config(serde_json::json!({
            "emojis": [item_json("e4")]
        }))
        .unwrap();
        assert_eq!(from_top_emojis.len(), 1);
        assert_eq!(from_top_emojis[0].id, "e4");

        let recs = parse_recommended_friends(&serde_json::json!({
            "recommItems": [
                { "userId": "101", "displayName": "A", "isSeen": 1 },
                { "userId": "102", "displayName": "B", "seen": true },
                { "userId": "103", "displayName": "C", "dataInfo": { "is_seen": 0 } },
                { "userId": "104", "displayName": "D" }
            ]
        }));
        assert_eq!(recs.len(), 4);
        assert!(recs[0].is_seen);
        assert!(recs[1].is_seen);
        assert!(!recs[2].is_seen);
        assert!(!recs[3].is_seen);
    }

    #[tokio::test]
    async fn get_enterprise_profiles_chunks_by_50_and_merges_over_http() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::with_capacity(8192);
                let mut tmp = [0u8; 4096];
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
                let first_line = header.lines().next().unwrap_or("");
                assert!(first_line.starts_with("POST /api/enterprise/profiles"));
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
                let enc_param = body
                    .split('&')
                    .find_map(|p| {
                        p.strip_prefix("params=")
                            .map(|enc| percent_decode_str(enc).decode_utf8().unwrap().into_owned())
                    })
                    .unwrap();
                let params_json: serde_json::Value =
                    serde_json::from_str(&crypto::decode_aes(&key_srv, &enc_param).unwrap())
                        .unwrap();
                let uids: Vec<String> = params_json["uids"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_string())
                    .collect();

                let mut map = serde_json::Map::new();
                for uid in &uids {
                    map.insert(uid.clone(), serde_json::json!({ "uid": uid, "org": "Acme" }));
                }
                cap_srv.lock().unwrap().push(uids);

                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": serde_json::Value::Object(map),
                });
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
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
            imei: "imei-ent".into(),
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
        session.login_info.zpw_service_map_v3.profile = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let uids: Vec<String> = (1..=53).map(|i| format!("u{i}")).collect();
        let profiles = client.get_enterprise_profiles(&uids).await.unwrap();
        assert_eq!(profiles.len(), 53);
        assert_eq!(profiles["u1"]["org"], "Acme");
        assert_eq!(profiles["u53"]["org"], "Acme");

        {
            let batches = captured.lock().unwrap();
            assert_eq!(batches.len(), 2);
            assert_eq!(batches[0].len(), 50);
            assert_eq!(batches[1].len(), 3);
        }

        let _ = srv.await;
    }

    #[tokio::test]
    async fn get_blocked_users_clamps_page_and_count_to_50() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first_line = req.lines().next().unwrap_or("");
            assert!(first_line.starts_with("GET /api/friend/blocklistv2?"));
            let query = first_line
                .split_whitespace()
                .nth(1)
                .and_then(|u| u.split_once('?'))
                .map(|(_, q)| q)
                .unwrap_or("");
            let enc_param = query
                .split('&')
                .find_map(|p| {
                    p.strip_prefix("params=")
                        .map(|enc| percent_decode_str(enc).decode_utf8().unwrap().into_owned())
                })
                .unwrap();
            let params_json: serde_json::Value =
                serde_json::from_str(&crypto::decode_aes(&key_srv, &enc_param).unwrap()).unwrap();
            *cap_srv.lock().unwrap() = Some(params_json);

            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "version": 1, "profiles": [], "has_more": 0 },
            });
            let outer = serde_json::json!({
                "error_code": 0,
                "error_message": "",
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
            imei: "imei-blk".into(),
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
        session.login_info.zpw_service_map_v3.friend = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let resp = client.get_blocked_users(0, 100).await.unwrap();
        assert!(resp.profiles.is_empty());
        let seen = captured.lock().unwrap().take().unwrap();
        assert_eq!(seen["page"], 1);
        assert_eq!(seen["count"], 50);
        assert_eq!(seen["avatar"], 75);

        let _ = srv.await;
    }

    #[test]
    fn parses_full_avatar_and_profile_extra_variants() {
        let snake_avatar: FullAvatarInfo = serde_json::from_value(serde_json::json!({
            "full_avatar": "https://cdn/full.jpg",
            "bk_full_avatar": "https://bk/full.jpg"
        }))
        .unwrap();
        assert_eq!(snake_avatar.full_avatar, "https://cdn/full.jpg");
        assert_eq!(snake_avatar.bk_full_avatar, "https://bk/full.jpg");

        let camel_avatar: FullAvatarInfo = serde_json::from_value(serde_json::json!({
            "fullAvatar": "https://cdn/camel.jpg",
            "bkFullAvatar": null
        }))
        .unwrap();
        assert_eq!(camel_avatar.full_avatar, "https://cdn/camel.jpg");
        assert_eq!(camel_avatar.bk_full_avatar, "");

        assert_eq!(
            parse_full_avatar(serde_json::Value::Null).unwrap(),
            FullAvatarInfo::default()
        );
        assert_eq!(
            parse_full_avatar(serde_json::json!({ "data": null })).unwrap(),
            FullAvatarInfo::default()
        );
        assert_eq!(
            parse_full_avatar(serde_json::json!({ "data": [] })).unwrap(),
            FullAvatarInfo::default()
        );
        assert_eq!(
            parse_full_avatar(serde_json::json!({
                "data": { "full_avatar": "https://cdn/nested.jpg" }
            }))
            .unwrap(),
            FullAvatarInfo {
                full_avatar: "https://cdn/nested.jpg".into(),
                bk_full_avatar: String::new(),
            }
        );

        let extra_camel: ProfileExtraInfo = serde_json::from_value(serde_json::json!({
            "photos": ["https://cdn/p1.jpg"],
            "bkPhotos": ["https://bk/p1.jpg"],
            "groupIds": [12345, "67890"]
        }))
        .unwrap();
        assert_eq!(extra_camel.photos, vec!["https://cdn/p1.jpg"]);
        assert_eq!(extra_camel.bk_photos, vec!["https://bk/p1.jpg"]);
        assert_eq!(extra_camel.group_ids, vec!["12345", "67890"]);

        let extra_null: ProfileExtraInfo = serde_json::from_value(serde_json::json!({
            "photos": null,
            "bkPhotos": null,
            "groupIds": null
        }))
        .unwrap();
        assert!(extra_null.photos.is_empty());
        assert!(extra_null.bk_photos.is_empty());
        assert!(extra_null.group_ids.is_empty());

        let parsed_extra = parse_profile_extra(serde_json::json!({
            "data": {
                "photos": ["https://cdn/p2.jpg", null, "  "],
                "bk_photos": null,
                "groupIds": [111, null, "222"]
            }
        }))
        .unwrap();
        assert_eq!(parsed_extra.photos, vec!["https://cdn/p2.jpg"]);
        assert!(parsed_extra.bk_photos.is_empty());
        assert_eq!(parsed_extra.group_ids, vec!["111", "222"]);
        assert_eq!(
            parse_profile_extra(serde_json::json!({ "data": null })).unwrap(),
            ProfileExtraInfo::default()
        );
    }

    #[test]
    fn profile_helpers_and_gid_payload_formatting() {
        assert_eq!(profile_os_code_for_target("windows"), "7");
        assert_eq!(profile_os_code_for_target("macos"), "6");
        assert_eq!(profile_os_code_for_target("linux"), "8");
        assert_eq!(profile_os_code_for_target("freebsd"), "8");

        let me_params = build_fetch_account_info_params("imei-me");
        assert_eq!(me_params["avatar_size"], 160);
        assert_eq!(me_params["imei"], "imei-me");

        let ava_params = build_full_avatar_params("20002", "imei-me");
        assert_eq!(ava_params["fid"], "20002");
        assert_eq!(ava_params["imei"], "imei-me");

        let extra_params = build_profile_extra_params("20002", "imei-me");
        assert_eq!(extra_params["profile_id"], "20002");
        assert_eq!(extra_params["imei"], "imei-me");

        let mode_params = build_update_user_mode_params(3);
        assert_eq!(mode_params["mode"], 3);

        let enc_params = build_encrypt_global_noise_ids_params(&["n1", "n2"]);
        assert_eq!(enc_params["noiseUids"], serde_json::json!(["n1", "n2"]));

        let dec_params = build_decrypt_global_noise_ids_params(&["g1", "g2"]).unwrap();
        assert_eq!(dec_params["globalUids"], serde_json::json!(r#"["g1","g2"]"#));

        let mut out = HashMap::new();
        merge_gid_map(
            serde_json::json!({
                "n1": "g1",
                "n2": 9002,
                "n3": null,
                "n4": "   ",
                "n5": true
            }),
            &mut out,
        )
        .unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out.get("n1").map(String::as_str), Some("g1"));
        assert_eq!(out.get("n2").map(String::as_str), Some("9002"));

        let mut literal_data_key = HashMap::new();
        merge_gid_map(serde_json::json!({ "data": "gid_literal" }), &mut literal_data_key).unwrap();
        assert_eq!(
            literal_data_key.get("data").map(String::as_str),
            Some("gid_literal")
        );
    }

    #[tokio::test]
    async fn profile_and_gid_endpoints_roundtrip_over_http() {
        use base64::Engine as _;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        type ReqRecord = (String, HashMap<String, String>, Option<serde_json::Value>);
        let captured: Arc<Mutex<Vec<ReqRecord>>> = Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..15 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::with_capacity(8192);
                let mut tmp = [0u8; 4096];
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
                let mut first = header.lines().next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("").to_string();
                assert_eq!(method, "GET");
                let pq = first.next().unwrap_or("");
                let parsed_url = url::Url::parse(&format!("http://localhost{pq}")).unwrap();
                let path = parsed_url.path().to_string();
                let query_map: HashMap<String, String> = parsed_url
                    .query_pairs()
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let decoded_params = query_map.get("params").map(|enc| {
                    let pt = crypto::decode_aes(&key_srv, enc).unwrap();
                    serde_json::from_str::<serde_json::Value>(&pt).unwrap()
                });
                cap_srv.lock().unwrap().push((
                    path.clone(),
                    query_map,
                    decoded_params.clone(),
                ));

                let data_json = match path.as_str() {
                    "/api/social/profile/me-v2" => serde_json::json!({
                        "profile": {
                            "userId": "10001",
                            "displayName": "Me User"
                        }
                    }),
                    "/api/social/profile/avatar" => {
                        let fid = decoded_params
                            .as_ref()
                            .and_then(|p| p.get("fid"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if fid == "20002" {
                            serde_json::json!({
                                "full_avatar": "https://cdn/full.jpg",
                                "bk_full_avatar": "https://bk/full.jpg"
                            })
                        } else {
                            serde_json::Value::Null
                        }
                    }
                    "/api/social/profile/extra" => serde_json::json!({
                        "photos": ["https://cdn/p1.jpg"],
                        "bkPhotos": null,
                        "groupIds": [1001, "1002"]
                    }),
                    "/api/social/profile/mode" => serde_json::json!({ "status": 0 }),
                    "/api/gid/encrypt" => {
                        let noise = decoded_params.as_ref().unwrap()["noiseUids"]
                            .as_array()
                            .unwrap();
                        let mut map = serde_json::Map::new();
                        for (idx, item) in noise.iter().enumerate() {
                            let uid = item.as_str().unwrap();
                            if idx == 0 {
                                map.insert(uid.to_string(), serde_json::json!(990001));
                            } else {
                                map.insert(uid.to_string(), serde_json::json!(format!("gid_{uid}")));
                            }
                        }
                        serde_json::Value::Object(map)
                    }
                    "/api/gid/decrypt" => {
                        let raw_str = decoded_params.as_ref().unwrap()["globalUids"]
                            .as_str()
                            .expect("globalUids must be JSON-encoded string");
                        let gids: Vec<String> = serde_json::from_str(raw_str).unwrap();
                        let mut map = serde_json::Map::new();
                        for (idx, gid) in gids.iter().enumerate() {
                            if idx == 0 {
                                map.insert(gid.clone(), serde_json::Value::Null);
                            } else if idx == 1 {
                                map.insert(gid.clone(), serde_json::json!(""));
                            } else {
                                map.insert(gid.clone(), serde_json::json!(format!("noise_{gid}")));
                            }
                        }
                        serde_json::Value::Object(map)
                    }
                    other => panic!("unexpected route {other}"),
                };

                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": data_json,
                });
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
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
            imei: "imei-prof".into(),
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
        session.login_info.zpw_service_map_v3.profile = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        assert!(client.encrypt_global_noise_ids(&[]).await.unwrap().is_empty());
        assert!(client.decrypt_global_noise_ids(&[]).await.unwrap().is_empty());
        assert!(client.get_full_avatar("  ").await.is_err());
        assert!(client.get_profile_extra("").await.is_err());

        let me = client.fetch_account_info().await.unwrap();
        assert_eq!(me.user_id, "10001");
        assert_eq!(me.display_name, "Me User");

        let ava = client.get_full_avatar("20002").await.unwrap();
        assert_eq!(ava.full_avatar, "https://cdn/full.jpg");
        assert_eq!(ava.bk_full_avatar, "https://bk/full.jpg");

        let empty_ava = client.get_full_avatar("30003").await.unwrap();
        assert_eq!(empty_ava, FullAvatarInfo::default());

        let extra = client.get_profile_extra("20002").await.unwrap();
        assert_eq!(extra.photos, vec!["https://cdn/p1.jpg"]);
        assert!(extra.bk_photos.is_empty());
        assert_eq!(extra.group_ids, vec!["1001", "1002"]);

        client.update_user_mode(2).await.unwrap();

        let noise_uids: Vec<String> = (1..=205).map(|i| format!("n{i}")).collect();
        let encrypted = client.encrypt_global_noise_ids(&noise_uids).await.unwrap();
        assert_eq!(encrypted.len(), 205);
        assert_eq!(encrypted.get("n1").map(String::as_str), Some("990001"));
        assert_eq!(encrypted.get("n205").map(String::as_str), Some("gid_n205"));

        let global_uids: Vec<String> = (1..=205).map(|i| format!("g{i}")).collect();
        let decrypted = client.decrypt_global_noise_ids(&global_uids).await.unwrap();
        assert_eq!(decrypted.len(), 195);
        assert!(!decrypted.contains_key("g1"));
        assert!(!decrypted.contains_key("g2"));
        assert_eq!(decrypted.get("g3").map(String::as_str), Some("noise_g3"));
        assert_eq!(decrypted.get("g205").map(String::as_str), Some("noise_g205"));

        {
            let log = captured.lock().unwrap();
            assert_eq!(log.len(), 15);
            assert_eq!(log[0].0, "/api/social/profile/me-v2");
            assert_eq!(
                log[0].1.get("os").map(String::as_str),
                Some(profile_os_query_value())
            );
            let me_p = log[0].2.as_ref().unwrap();
            assert_eq!(me_p["avatar_size"], 160);
            assert_eq!(me_p["imei"], "imei-prof");

            assert_eq!(log[4].0, "/api/social/profile/mode");
            assert_eq!(log[4].2.as_ref().unwrap()["mode"], 2);

            let enc_lens: Vec<usize> = log[5..10]
                .iter()
                .map(|entry| {
                    entry.2.as_ref().unwrap()["noiseUids"]
                        .as_array()
                        .unwrap()
                        .len()
                })
                .collect();
            assert_eq!(enc_lens, vec![50, 50, 50, 50, 5]);

            let dec_lens: Vec<usize> = log[10..15]
                .iter()
                .map(|entry| {
                    serde_json::from_str::<Vec<String>>(
                        entry.2.as_ref().unwrap()["globalUids"].as_str().unwrap(),
                    )
                    .unwrap()
                    .len()
                })
                .collect();
            assert_eq!(dec_lens, vec![50, 50, 50, 50, 5]);
        }

        let _ = srv.await;
    }

    #[test]
    fn parse_me_v2_user_merges_biz_and_find_user_accepts_camel_case() {
        let user_with_existing_pkg = parse_me_v2_user(serde_json::json!({
            "profile": {
                "userId": "10001",
                "displayName": "Shop Owner",
                "bizPkg": { "pkgId": 2 }
            },
            "biz": {
                "desc": "Cửa hàng A",
                "addr": "10 Nguyễn Huệ",
                "website": "https://shop.example.com",
                "email": "contact@shop.example.com"
            }
        }))
        .unwrap();
        assert_eq!(user_with_existing_pkg.user_id, "10001");
        let pkg = user_with_existing_pkg.biz_pkg.unwrap();
        assert_eq!(pkg["pkgId"], 2);
        assert_eq!(pkg["biz"]["desc"], "Cửa hàng A");
        assert_eq!(pkg["biz"]["addr"], "10 Nguyễn Huệ");
        assert_eq!(pkg["biz"]["website"], "https://shop.example.com");
        assert_eq!(pkg["biz"]["email"], "contact@shop.example.com");

        let extracted = crate::extract_biz_profile_from_pkg_json(&pkg.to_string()).unwrap();
        assert_eq!(extracted.desc, "Cửa hàng A");

        let user_without_pkg = parse_me_v2_user(serde_json::json!({
            "profile": {
                "userId": "10002"
            },
            "biz": {
                "desc": "Only Biz"
            }
        }))
        .unwrap();
        assert_eq!(
            user_without_pkg.biz_pkg,
            Some(serde_json::json!({ "biz": { "desc": "Only Biz" } }))
        );

        let user_empty_biz = parse_me_v2_user(serde_json::json!({
            "profile": {
                "userId": "10003",
                "bizPkg": { "pkgId": 0 }
            },
            "biz": {}
        }))
        .unwrap();
        assert_eq!(
            user_empty_biz.biz_pkg,
            Some(serde_json::json!({ "pkgId": 0 }))
        );

        assert!(build_biz_profile_params("   ").is_err());
        assert_eq!(
            build_biz_profile_params("  20002  ").unwrap(),
            serde_json::json!({ "fid": "20002" })
        );

        let nested_biz: crate::BizProfileInfo = parse_biz_profile_response(serde_json::json!({
            "biz": {
                "desc": "Studio",
                "cate": 12,
                "cateName": "Design",
                "addr": "Q1",
                "website": "https://studio.vn",
                "email": "hi@studio.vn"
            }
        }))
        .unwrap()
        .unwrap();
        assert_eq!(nested_biz.cate, Some(12));
        assert_eq!(nested_biz.cate_name, "Design");

        let root_biz = parse_biz_profile_response(serde_json::json!({
            "desc": "Root Desc"
        }))
        .unwrap()
        .unwrap();
        assert_eq!(root_biz.desc, "Root Desc");

        assert!(
            parse_biz_profile_response(serde_json::json!({}))
                .unwrap()
                .is_none()
        );
        assert!(
            parse_biz_profile_response(serde_json::json!({ "biz": null }))
                .unwrap()
                .is_none()
        );
        assert!(
            parse_biz_profile_response(serde_json::Value::Null)
                .unwrap()
                .is_none()
        );

        let found: FindUserResult = serde_json::from_value(serde_json::json!({
            "userId": 99001,
            "zaloName": "Lan Z",
            "displayName": "Lan Nguyễn",
            "username": "lan_nguyen",
            "gender": 1
        }))
        .unwrap();
        assert_eq!(found.uid, "99001");
        assert_eq!(found.zalo_name, "Lan Z");
        assert_eq!(found.display_name, "Lan Nguyễn");
        assert_eq!(found.username, "lan_nguyen");
        assert_eq!(found.gender, 1);
    }

    #[tokio::test]
    async fn get_biz_profile_info_roundtrips_post_encrypted_over_http() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: Arc<Mutex<Option<(String, String, serde_json::Value)>>> =
            Arc::new(Mutex::new(None));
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
            let mut first = header.lines().next().unwrap_or("").split_whitespace();
            let method = first.next().unwrap_or("").to_string();
            let pq = first.next().unwrap_or("").to_string();
            let path = url::Url::parse(&format!("http://localhost{pq}"))
                .unwrap()
                .path()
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
            let enc_param = body
                .split('&')
                .find_map(|p| {
                    p.strip_prefix("params=")
                        .map(|enc| percent_decode_str(enc).decode_utf8().unwrap().into_owned())
                })
                .unwrap();
            let decoded: serde_json::Value =
                serde_json::from_str(&crypto::decode_aes(&key_srv, &enc_param).unwrap()).unwrap();
            *cap_srv.lock().unwrap() = Some((method, path, decoded));

            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": {
                    "biz": {
                        "desc": "Tiệm Bánh",
                        "addr": "55 Hai Bà Trưng"
                    }
                }
            });
            let outer = serde_json::json!({
                "error_code": 0,
                "error_message": "",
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
            imei: "imei-biz".into(),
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
        session.login_info.zpw_service_map_v3.profile = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        assert!(client.get_biz_profile_info("  ").await.is_err());
        let info = client
            .get_biz_profile_info(" 20002 ")
            .await
            .unwrap()
            .expect("biz profile");
        assert_eq!(info.desc, "Tiệm Bánh");
        assert_eq!(info.addr, "55 Hai Bà Trưng");

        let (method, path, payload) = captured.lock().unwrap().take().unwrap();
        assert_eq!(method, "POST");
        assert_eq!(path, "/api/social/friend/get-bizacc");
        assert_eq!(payload, serde_json::json!({ "fid": "20002" }));

        let _ = srv.await;
    }

    #[test]
    fn parses_friend_request_status_profile_rank_and_find_user_default_gender() {
        assert_eq!(
            parse_friend_request_status(serde_json::json!({
                "is_requested": true,
                "is_requesting": false
            }))
            .unwrap(),
            FriendRequestStatus {
                is_requested: true,
                is_requesting: false,
            }
        );
        assert_eq!(
            parse_friend_request_status(serde_json::json!({
                "isRequested": 1,
                "isRequesting": 0
            }))
            .unwrap(),
            FriendRequestStatus {
                is_requested: true,
                is_requesting: false,
            }
        );
        assert_eq!(
            parse_friend_request_status(serde_json::json!({
                "data": {
                    "isRequested": 0,
                    "isRequesting": 1
                }
            }))
            .unwrap(),
            FriendRequestStatus {
                is_requested: false,
                is_requesting: true,
            }
        );
        assert_eq!(
            parse_friend_request_status(serde_json::json!([])).unwrap(),
            FriendRequestStatus::default()
        );
        assert_eq!(
            parse_friend_request_status(serde_json::json!({ "data": [] })).unwrap(),
            FriendRequestStatus::default()
        );
        assert_eq!(
            parse_friend_request_status(serde_json::Value::Null).unwrap(),
            FriendRequestStatus::default()
        );
        assert_eq!(
            parse_friend_request_status(serde_json::json!({ "data": null })).unwrap(),
            FriendRequestStatus::default()
        );

        assert_eq!(
            parse_profile_rank(serde_json::json!({ "rankType": "WHITE" })).unwrap(),
            ProfileRankInfo {
                rank_type: "WHITE".into(),
            }
        );
        assert_eq!(
            parse_profile_rank(serde_json::json!({ "data": { "rankType": "GRAY" } })).unwrap(),
            ProfileRankInfo {
                rank_type: "GRAY".into(),
            }
        );
        assert_eq!(
            parse_profile_rank(serde_json::json!({ "rank_type": " black " })).unwrap(),
            ProfileRankInfo {
                rank_type: "BLACK".into(),
            }
        );
        assert_eq!(
            parse_profile_rank(serde_json::json!([])).unwrap(),
            ProfileRankInfo::default()
        );
        assert_eq!(
            parse_profile_rank(serde_json::Value::Null).unwrap(),
            ProfileRankInfo::default()
        );
        assert_eq!(
            parse_profile_rank(serde_json::json!({ "data": null })).unwrap(),
            ProfileRankInfo::default()
        );

        let missing_gender: FindUserResult = serde_json::from_value(serde_json::json!({
            "userId": "99002",
            "displayName": "No Gender"
        }))
        .unwrap();
        assert_eq!(missing_gender.gender, -1);

        let male: FindUserResult = serde_json::from_value(serde_json::json!({
            "userId": "99003",
            "gender": 0
        }))
        .unwrap();
        assert_eq!(male.gender, 0);
    }

    #[test]
    fn parse_status_response_handles_object_null_bool_array_and_int_payloads() {
        assert_eq!(
            parse_status_response(serde_json::json!({ "status": 1 })).unwrap(),
            StatusResponse { status: 1 }
        );
        assert_eq!(
            parse_status_response(serde_json::Value::Null).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!(true)).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!([])).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!(0)).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!(1)).unwrap(),
            StatusResponse { status: 1 }
        );
    }

    #[test]
    fn parse_status_response_accepts_false_and_plain_string_and_checks_inner_error_code() {
        assert_eq!(
            parse_status_response(serde_json::json!(false)).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!("ok")).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!("\"ok\"")).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!({ "error_code": 0, "data": false })).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!("{\"error_code\":0,\"data\":\"ok\"}"))
                .unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!(1.5)).unwrap(),
            StatusResponse { status: 0 }
        );

        let err_obj = parse_status_response(serde_json::json!({
            "error_code": 162,
            "error_message": "Not allowed"
        }))
        .unwrap_err();
        assert_eq!(err_obj.api_code(), Some(162));

        let err_str = parse_status_response(serde_json::json!(
            "{\"error_code\": 201, \"error_message\": \"Failed\"}"
        ))
        .unwrap_err();
        assert_eq!(err_str.api_code(), Some(201));
    }
}
