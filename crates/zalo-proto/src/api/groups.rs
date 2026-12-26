use std::collections::{HashMap, HashSet};

use chrono::Utc;
use reqwest::multipart::{Form, Part};

use crate::client::ZaloClient;
use crate::crypto;
use crate::error::{Result, ZaloError};
use crate::models::{
    AddUserToGroupResponse, BlockedGroupMembersResponse, CommunityQuotaInfo, CreateGroupOptions,
    CreateGroupResponse, CreatePollOptions, GetAllGroupsResponse, GetGroupChatHistoryResponse,
    GetGroupMembersInfoResponse, GroupInfo, GroupInfoResponse, GroupInvitationItem,
    GroupInvitationsResponse, GroupLinkDetail, GroupLinkInfo, GroupMember, GroupSetting,
    LeaveGroupResponse, PendingGroupMember, PollDetail, RemoveUserFromGroupResponse,
    StatusResponse, ThreadType, ZpwServiceMap, de_bool_from_any, split_raw_messages,
};
pub use crate::models::MultiGroupActionStatus;

const MAX_GROUP_LINK_INFO_PAGES: u32 = 20;

impl ZaloClient {
    /// Lists all joined group IDs and their version map (`/api/group/getlg/v4`).
    pub async fn get_all_groups(&self) -> Result<GetAllGroupsResponse> {
        let base = pick_group_or_poll_base(self.service_map())?;
        let url_str = format!("{base}/api/group/getlg/v4");
        let val = self.get_plain_value(&url_str).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(GetAllGroupsResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Fetches detailed group metadata for one or more group IDs (`/api/group/getmg-v2`).
    pub async fn get_group_info(&self, group_ids: &[&str]) -> Result<GroupInfoResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/getmg-v2");
        let mut grid_ver_map = HashMap::with_capacity(group_ids.len());
        for id in group_ids {
            grid_ver_map.insert((*id).to_string(), 0u32);
        }
        let params = serde_json::json!({
            "gridVerMap": serde_json::to_string(&grid_ver_map)?,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(GroupInfoResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Fetches member profiles by user IDs (`/api/social/group/members`).
    pub async fn get_group_members_info(
        &self,
        member_ids: &[&str],
    ) -> Result<GetGroupMembersInfoResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().profile, "profile")?;
        let url_str = format!("{base}/api/social/group/members");
        let mapped: Vec<String> = member_ids
            .iter()
            .map(|id| {
                if id.ends_with("_0") {
                    (*id).to_string()
                } else {
                    format!("{id}_0")
                }
            })
            .collect();
        let params = serde_json::json!({
            "friend_pversion_map": mapped,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(GetGroupMembersInfoResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Fetches group chat history via `/api/group/history`.
    pub async fn get_group_chat_history(
        &self,
        group_id: &str,
        count: u32,
    ) -> Result<GetGroupChatHistoryResponse> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/history");
        let params = serde_json::json!({
            "grid": grid,
            "count": count,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_group_history(self.uid(), val)
    }

    /// Creates a new group (`/api/group/create/v2`).
    pub async fn create_group(&self, options: &CreateGroupOptions) -> Result<CreateGroupResponse> {
        if options.members.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Group must have at least one member".into(),
            ));
        }

        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/create/v2");
        let now_ms = Utc::now().timestamp_millis();
        let (gname, name_changed) = match options.name.as_deref() {
            Some(name) if !name.is_empty() => (name.to_string(), 1),
            _ => (now_ms.to_string(), 0),
        };
        let params = build_create_group_params(
            now_ms,
            &gname,
            name_changed,
            &options.members,
            self.language(),
            self.imei(),
        );
        self.get_encrypted_json(&url_str, &params, &[]).await
    }

    /// Renames a group (`/api/group/updateinfo`).
    pub async fn change_group_name(
        &self,
        name: &str,
        group_id: &str,
    ) -> Result<StatusResponse> {
        let gname = if name.is_empty() {
            Utc::now().timestamp_millis().to_string()
        } else {
            name.to_string()
        };
        self.send_update_group_info(group_id, &gname, None).await
    }

    /// Updates a group's name and description (`/api/group/updateinfo`).
    pub async fn update_group_description(
        &self,
        group_id: &str,
        name: &str,
        desc: &str,
    ) -> Result<StatusResponse> {
        self.send_update_group_info(group_id, name, Some(desc)).await
    }

    async fn send_update_group_info(
        &self,
        group_id: &str,
        gname: &str,
        gdesc: Option<&str>,
    ) -> Result<StatusResponse> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/updateinfo");
        let params = build_update_group_info_params(grid, gname, gdesc, self.imei());
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Invites one or more users into `group_id` (`/api/group/invite/v2`).
    pub async fn add_user_to_group(
        &self,
        member_ids: &[&str],
        group_id: &str,
    ) -> Result<AddUserToGroupResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/invite/v2");
        let member_types = vec![-1i32; member_ids.len()];
        let params = serde_json::json!({
            "grid": group_id,
            "members": member_ids,
            "memberTypes": member_types,
            "imei": self.imei(),
            "clientLang": self.language(),
        });
        self.post_encrypted_json(&url_str, &params, &[]).await
    }

    /// Kicks one or more users from `group_id` (`/api/group/kickout`).
    pub async fn remove_user_from_group(
        &self,
        member_ids: &[&str],
        group_id: &str,
    ) -> Result<RemoveUserFromGroupResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/kickout");
        let params = serde_json::json!({
            "grid": group_id,
            "members": member_ids,
            "imei": self.imei(),
        });
        self.post_encrypted_json(&url_str, &params, &[]).await
    }

    /// Leaves `group_id` (`/api/group/leave`).
    pub async fn leave_group(
        &self,
        group_id: &str,
        silent: bool,
    ) -> Result<LeaveGroupResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/leave");
        let params = serde_json::json!({
            "grids": [group_id],
            "imei": self.imei(),
            "silent": if silent { 1 } else { 0 },
            "language": self.language(),
        });
        self.post_encrypted_json(&url_str, &params, &[]).await
    }

    /// Fetches the current invite link status for `group_id` (`/api/group/link/detail`).
    pub async fn get_group_link_detail(&self, group_id: &str) -> Result<GroupLinkDetail> {
        self.request_group_link("/api/group/link/detail", group_id).await
    }

    /// Generates and returns a new invite link for `group_id` (`/api/group/link/new`).
    pub async fn renew_group_link(&self, group_id: &str) -> Result<GroupLinkDetail> {
        self.request_group_link("/api/group/link/new", group_id).await
    }

    async fn request_group_link(&self, path: &str, group_id: &str) -> Result<GroupLinkDetail> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}{path}");
        let params = serde_json::json!({
            "grid": grid,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_group_link_detail(val)
    }

    /// Promotes one or more members to deputy admin in `group_id` (`/api/group/admins/add`).
    pub async fn add_group_admin(
        &self,
        group_id: &str,
        member_ids: &[&str],
    ) -> Result<serde_json::Value> {
        self.update_group_admins("/api/group/admins/add", group_id, member_ids)
            .await
    }

    /// Demotes one or more deputy admins in `group_id` (`/api/group/admins/remove`).
    pub async fn remove_group_admin(
        &self,
        group_id: &str,
        member_ids: &[&str],
    ) -> Result<serde_json::Value> {
        self.update_group_admins("/api/group/admins/remove", group_id, member_ids)
            .await
    }

    async fn update_group_admins(
        &self,
        path: &str,
        group_id: &str,
        member_ids: &[&str],
    ) -> Result<serde_json::Value> {
        let grid = clean_group_id(group_id)?;
        if member_ids.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing member_ids".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}{path}");
        let params = serde_json::json!({
            "grid": grid,
            "members": member_ids,
            "imei": self.imei(),
        });
        self.get_encrypted_value(&url_str, &params, &[]).await
    }

    /// Creates a new poll in `group_id` (`/api/poll/create`).
    pub async fn create_poll(
        &self,
        group_id: &str,
        options: &CreatePollOptions,
    ) -> Result<PollDetail> {
        let grid = clean_group_id(group_id)?;
        if options.question.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Poll question cannot be empty".into()));
        }
        if options.options.is_empty() {
            return Err(ZaloError::InvalidArgument("Poll must have at least one option".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_poll, "group_poll")?;
        let url_str = format!("{base}/api/poll/create");
        let params = serde_json::json!({
            "group_id": grid,
            "question": options.question,
            "options": options.options,
            "allow_multi_choices": options.allow_multi_choices,
            "allow_add_new_option": options.allow_add_new_option,
            "is_anonymous": options.is_anonymous,
            "is_hide_vote_preview": options.is_hide_vote_preview,
            "poll_type": 0,
            "expired_time": options.expired_time,
            "pinAct": if options.pin_to_board { 1 } else { 0 },
            "src": 0,
            "imei": self.imei(),
        });
        self.post_encrypted_json(&url_str, &params, &[]).await
    }

    /// Fetches poll details and vote breakdown (`/api/poll/detail`).
    pub async fn get_poll_detail(&self, poll_id: i64) -> Result<PollDetail> {
        if poll_id <= 0 {
            return Err(ZaloError::InvalidArgument("Invalid poll_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_poll, "group_poll")?;
        let url_str = format!("{base}/api/poll/detail");
        let params = serde_json::json!({
            "poll_id": poll_id,
            "imei": self.imei(),
        });
        self.get_encrypted_json(&url_str, &params, &[]).await
    }

    /// Submits votes for `option_ids` on `poll_id` (`/api/poll/vote`).
    pub async fn vote_poll(&self, poll_id: i64, option_ids: &[i64]) -> Result<PollDetail> {
        if poll_id <= 0 {
            return Err(ZaloError::InvalidArgument("Invalid poll_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_poll, "group_poll")?;
        let url_str = format!("{base}/api/poll/vote");
        let params = serde_json::json!({
            "poll_id": poll_id,
            "option_ids": option_ids,
            "imei": self.imei(),
        });
        self.get_encrypted_json(&url_str, &params, &[]).await
    }

    /// Locks/ends an active poll (`/api/poll/end`).
    pub async fn lock_poll(&self, poll_id: i64) -> Result<serde_json::Value> {
        if poll_id <= 0 {
            return Err(ZaloError::InvalidArgument("Invalid poll_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_poll, "group_poll")?;
        let url_str = format!("{base}/api/poll/end");
        let params = serde_json::json!({
            "poll_id": poll_id,
            "imei": self.imei(),
        });
        self.post_encrypted_value(&url_str, &params, &[]).await
    }

    /// Appends new poll options and optionally votes for options in a single request (`/api/poll/option/add`).
    pub async fn add_poll_options(
        &self,
        poll_id: i64,
        new_options: &[&str],
        voted_option_ids: &[i64],
    ) -> Result<PollDetail> {
        if poll_id <= 0 || new_options.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Invalid poll_id or empty new_options".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group_poll, "group_poll")?;
        let url_str = format!("{base}/api/poll/option/add");
        let params = build_add_poll_options_params(poll_id, new_options, voted_option_ids)?;
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(PollDetail::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Updates group permissions and configuration flags (`/api/group/setting/update`).
    pub async fn update_group_settings(
        &self,
        group_id: &str,
        settings: &GroupSetting,
    ) -> Result<StatusResponse> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/setting/update");
        let mut body = match serde_json::to_value(settings)? {
            serde_json::Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        body.insert("grid".into(), serde_json::json!(grid));
        body.insert("imei".into(), serde_json::json!(self.imei()));
        let val = self
            .get_encrypted_value(&url_str, &serde_json::Value::Object(body), &[])
            .await?;
        parse_status_response(val)
    }

    /// Uploads and sets the group's avatar image (`/api/group/upavatar`).
    pub async fn upload_group_avatar(
        &self,
        group_id: &str,
        image_bytes: &[u8],
        filename: &str,
        width: u32,
        height: u32,
    ) -> Result<serde_json::Value> {
        let grid = clean_group_id(group_id)?;
        if image_bytes.is_empty() || filename.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing image_bytes or filename for upload_group_avatar".into(),
            ));
        }
        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = format!("{file_base}/api/group/upavatar");
        let client_id = Utc::now().timestamp_millis();
        let params = serde_json::json!({
            "grid": grid,
            "avatarSize": 240,
            "clientId": client_id,
            "originWidth": width,
            "originHeight": height,
            "imei": self.imei(),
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

    /// Lists users waiting for join approval in `group_id` (`/api/group/pending-mems/list`).
    pub async fn get_pending_group_members(
        &self,
        group_id: &str,
    ) -> Result<Vec<PendingGroupMember>> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/pending-mems/list");
        let params = serde_json::json!({
            "grid": grid,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_pending_group_members(val)
    }

    /// Approves or rejects pending join requests (`/api/group/pending-mems/review`).
    pub async fn review_pending_group_members(
        &self,
        group_id: &str,
        members: &[&str],
        approve: bool,
    ) -> Result<StatusResponse> {
        let grid = clean_group_id(group_id)?;
        if members.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing members".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/pending-mems/review");
        let params = serde_json::json!({
            "grid": grid,
            "members": members,
            "isApprove": if approve { 1 } else { 0 },
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Lists paginated blocked members in `group_id` (`/api/group/blockedmems/list`).
    pub async fn get_blocked_group_members(
        &self,
        group_id: &str,
        page: u32,
        count: u32,
    ) -> Result<BlockedGroupMembersResponse> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/blockedmems/list");
        let params = serde_json::json!({
            "grid": grid,
            "page": page,
            "count": count,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_blocked_group_members(val)
    }

    /// Blocks one or more users from `group_id` (`/api/group/blockedmems/add`).
    pub async fn block_group_members(
        &self,
        group_id: &str,
        members: &[&str],
    ) -> Result<StatusResponse> {
        self.update_blocked_group_members("/api/group/blockedmems/add", group_id, members)
            .await
    }

    /// Unblocks one or more users from `group_id` (`/api/group/blockedmems/remove`).
    pub async fn unblock_group_members(
        &self,
        group_id: &str,
        members: &[&str],
    ) -> Result<StatusResponse> {
        self.update_blocked_group_members("/api/group/blockedmems/remove", group_id, members)
            .await
    }

    async fn update_blocked_group_members(
        &self,
        path: &str,
        group_id: &str,
        members: &[&str],
    ) -> Result<StatusResponse> {
        let grid = clean_group_id(group_id)?;
        if members.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing members".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}{path}");
        let params = serde_json::json!({
            "grid": grid,
            "members": members,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Transfers primary ownership of `group_id` to `new_admin_id` (`/api/group/change-owner`).
    pub async fn change_group_owner(
        &self,
        group_id: &str,
        new_admin_id: &str,
    ) -> Result<StatusResponse> {
        let grid = clean_group_id(group_id)?;
        let owner_id = new_admin_id.trim();
        if owner_id.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing new_admin_id".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/change-owner");
        let params = serde_json::json!({
            "grid": grid,
            "newAdminId": owner_id,
            "imei": self.imei(),
            "language": self.language(),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Permanently dissolves/disperses `group_id` (`/api/group/disperse`).
    pub async fn disperse_group(&self, group_id: &str) -> Result<StatusResponse> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/disperse");
        let params = serde_json::json!({
            "imei": self.imei(),
            "grid": grid,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Disables the current group invite link (`/api/group/link/disable`).
    pub async fn disable_group_link(&self, group_id: &str) -> Result<StatusResponse> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/link/disable");
        let params = serde_json::json!({
            "grid": grid,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Resolves group preview details from a group invite link (`/api/group/link/ginfo`).
    pub async fn get_group_info_by_link(&self, link: &str) -> Result<GroupLinkInfo> {
        let trimmed = link.trim();
        if trimmed.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing invite link".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/link/ginfo");

        let mut merged: Option<GroupLinkInfo> = None;
        let mut seen_admins = HashSet::new();
        let mut seen_mems = HashSet::new();

        for mpage in 1..=MAX_GROUP_LINK_INFO_PAGES {
            let params = serde_json::json!({
                "link": trimmed,
                "avatar_size": 160,
                "member_avatar_size": 160,
                "mpage": mpage,
            });
            let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
            let page = parse_group_link_info(val)?;
            let has_more = page.has_more_member;
            match merged.as_mut() {
                None => {
                    let mut first = page;
                    let initial_admins = std::mem::take(&mut first.admins);
                    let initial_mems = std::mem::take(&mut first.current_mems);
                    append_unique_group_members(
                        &mut first.admins,
                        &mut seen_admins,
                        initial_admins,
                    );
                    append_unique_group_members(
                        &mut first.current_mems,
                        &mut seen_mems,
                        initial_mems,
                    );
                    merged = Some(first);
                }
                Some(acc) => {
                    merge_group_link_info_page(acc, page, &mut seen_admins, &mut seen_mems);
                }
            }
            if !has_more {
                break;
            }
        }

        merged.ok_or_else(|| ZaloError::api(None, "Group invite link returned empty data"))
    }

    /// Joins a group using its invite link (`/api/group/link/join`).
    pub async fn join_group_by_link(&self, link: &str) -> Result<StatusResponse> {
        let trimmed = link.trim();
        if trimmed.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing invite link".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/link/join");
        let params = serde_json::json!({
            "link": trimmed,
            "clientLang": self.language(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Lists paginated pending group invitations (`/api/group/inv-box/list`).
    pub async fn get_group_invitations(
        &self,
        page: u32,
        count: u32,
    ) -> Result<GroupInvitationsResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/inv-box/list");
        let params = serde_json::json!({
            "mpage": 1,
            "page": page,
            "invPerPage": count,
            "mcount": 10,
            "avatar_size": 120,
            "member_avatar_size": 120,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_group_invitations(val)
    }

    /// Accepts a pending group invitation from the invite inbox (`/api/group/inv-box/join`).
    pub async fn join_group_invitation(&self, group_id: &str) -> Result<StatusResponse> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/inv-box/join");
        let params = serde_json::json!({
            "grid": grid,
            "lang": self.language(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Deletes (and optionally blocks) pending group invitations (`/api/group/inv-box/mdel-inv`).
    pub async fn delete_group_invitations(
        &self,
        group_ids: &[&str],
        block: bool,
    ) -> Result<StatusResponse> {
        if group_ids.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing group_ids".into()));
        }
        let cleaned: Vec<&str> = group_ids
            .iter()
            .map(|g| g.strip_prefix('g').unwrap_or(g).trim())
            .filter(|g| !g.is_empty())
            .collect();
        if cleaned.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing valid group_ids".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/inv-box/mdel-inv");
        let params = build_delete_group_invitations_params(&cleaned, block)?;
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Upgrades a group to a Zalo community (`/api/group/upgrade/community`).
    pub async fn upgrade_group_to_community(&self, group_id: &str) -> Result<StatusResponse> {
        let grid = clean_group_id(group_id)?;
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/upgrade/community");
        let params = serde_json::json!({
            "grId": grid,
            "language": effective_group_lang(self.language()),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Queries account or group community quota (`/api/group/quota/community`).
    pub async fn get_community_quota(
        &self,
        group_id: Option<&str>,
    ) -> Result<CommunityQuotaInfo> {
        let gr_id = match group_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => serde_json::Value::String(clean_group_id(id)?.to_string()),
            None => serde_json::Value::Null,
        };
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/quota/community");
        let params = serde_json::json!({
            "language": effective_group_lang(self.language()),
            "grId": gr_id,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_community_quota(val)
    }

    /// Checks whether adding/upgrading a member passes community member quota (`/api/group/quota/members-comm`).
    pub async fn check_community_member_quota(
        &self,
        group_id: &str,
        uid: &str,
    ) -> Result<CommunityQuotaInfo> {
        let grid = clean_group_id(group_id)?;
        let clean_uid = uid.trim();
        if clean_uid.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing uid".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/quota/members-comm");
        let params = serde_json::json!({
            "language": effective_group_lang(self.language()),
            "grId": grid,
            "uid": clean_uid,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_community_quota(val)
    }

    /// Fetches group metadata with paginated member list (`/api/group/getgi/v2`).
    pub async fn get_group_info_page(
        &self,
        group_id: &str,
        mpage: i32,
        mcount: i32,
    ) -> Result<GroupInfo> {
        let grid = clean_group_id(group_id)?;
        if mpage <= 0 || mcount <= 0 {
            return Err(ZaloError::InvalidArgument(
                "mpage and mcount must be positive integers".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/getgi/v2");
        let params = serde_json::json!({
            "grid": grid,
            "avatar_size": 160,
            "member_avatar_size": 160,
            "mpage": mpage,
            "mcount": mcount,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_group_info_page(val, grid)
    }

    /// Invites a user to multiple groups in one request (`GET /api/group/invite/multi`).
    pub async fn invite_user_multi_groups(
        &self,
        grids: &[String],
        member: &str,
        member_type: i32,
        src_interaction: i32,
        client_lang: &str,
    ) -> Result<HashMap<String, MultiGroupActionStatus>> {
        let cleaned = clean_group_id_list(grids)?;
        let clean_member = member.trim();
        if clean_member.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing member".into()));
        }
        let lang = if client_lang.trim().is_empty() {
            effective_group_lang(self.language())
        } else {
            client_lang.trim()
        };
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/invite/multi");
        let params = serde_json::json!({
            "grids": cleaned,
            "member": clean_member,
            "memberType": member_type,
            "srcInteraction": src_interaction,
            "clientLang": lang,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_multi_group_action_map(val)
    }

    /// Kicks a user from multiple groups in one request (`GET /api/group/kickout/multi`).
    pub async fn kickout_user_multi_groups(
        &self,
        grids: &[String],
        member: &str,
        src_interaction: i32,
    ) -> Result<HashMap<String, MultiGroupActionStatus>> {
        let cleaned = clean_group_id_list(grids)?;
        let clean_member = member.trim();
        if clean_member.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing member".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
        let url_str = format!("{base}/api/group/kickout/multi");
        let params = serde_json::json!({
            "grids": cleaned,
            "member": clean_member,
            "srcInteraction": src_interaction,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_multi_group_action_map(val)
    }
}

fn clean_group_id_list(grids: &[String]) -> Result<Vec<&str>> {
    if grids.is_empty() {
        return Err(ZaloError::InvalidArgument("Missing grids".into()));
    }
    let cleaned: Vec<&str> = grids
        .iter()
        .map(|g| g.strip_prefix('g').unwrap_or(g).trim())
        .filter(|g| !g.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Err(ZaloError::InvalidArgument("Missing valid grids".into()));
    }
    Ok(cleaned)
}

fn parse_multi_group_action_map(
    val: serde_json::Value,
) -> Result<HashMap<String, MultiGroupActionStatus>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(HashMap::new());
    };
    let keys = ["grid_message_map", "gridMessageMap", "grid_error_map", "gridErrorMap"];
    let has_wrapper_key = keys.iter().any(|k| parsed.get(*k).is_some());
    let map_val = if has_wrapper_key {
        let Some(non_empty) = keys
            .iter()
            .find_map(|k| {
                parsed.get(*k).filter(|v| match v {
                    serde_json::Value::Null => false,
                    serde_json::Value::Object(m) => !m.is_empty(),
                    serde_json::Value::String(s) => !s.trim().is_empty(),
                    _ => true,
                })
            })
            .cloned()
        else {
            return Ok(HashMap::new());
        };
        non_empty
    } else {
        parsed
    };
    let Some(map_parsed) = parse_value_if_json_str(map_val)? else {
        return Ok(HashMap::new());
    };
    let Some(obj) = map_parsed.as_object() else {
        return Ok(HashMap::new());
    };
    let mut out = HashMap::with_capacity(obj.len());
    for (grid, raw_entry) in obj {
        let entry = match raw_entry {
            serde_json::Value::Number(n) => MultiGroupActionStatus {
                error_code: n.as_i64().unwrap_or(0),
                error_message: String::new(),
            },
            serde_json::Value::String(s) => {
                let trimmed = s.trim();
                if let Ok(code) = trimmed.parse::<i64>() {
                    MultiGroupActionStatus {
                        error_code: code,
                        error_message: String::new(),
                    }
                } else if trimmed.starts_with('{') {
                    serde_json::from_str::<MultiGroupActionStatus>(trimmed)?
                } else {
                    MultiGroupActionStatus {
                        error_code: 0,
                        error_message: trimmed.to_string(),
                    }
                }
            }
            serde_json::Value::Object(_) => serde_json::from_value(raw_entry.clone())?,
            _ => MultiGroupActionStatus::default(),
        };
        out.insert(grid.clone(), entry);
    }
    Ok(out)
}

fn effective_group_lang(lang: &str) -> &str {
    let trimmed = lang.trim();
    if trimmed.is_empty() { "vi" } else { trimmed }
}

fn parse_community_quota(val: serde_json::Value) -> Result<CommunityQuotaInfo> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(CommunityQuotaInfo::default());
    };
    Ok(serde_json::from_value(parsed)?)
}

fn parse_group_info_page(val: serde_json::Value, grid: &str) -> Result<GroupInfo> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(GroupInfo::default());
    };
    if let Some(map) = parsed.get("gridInfoMap").and_then(|v| v.as_object())
        && let Some(entry) = map.get(grid)
    {
        return Ok(serde_json::from_value(entry.clone())?);
    }
    Ok(serde_json::from_value(parsed)?)
}

fn clean_group_id(group_id: &str) -> Result<&str> {
    let grid = group_id.strip_prefix('g').unwrap_or(group_id).trim();
    if grid.is_empty() {
        return Err(ZaloError::InvalidArgument("Missing group_id".into()));
    }
    Ok(grid)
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

fn build_create_group_params(
    now_ms: i64,
    gname: &str,
    name_changed: i32,
    members: &[String],
    client_lang: &str,
    imei: &str,
) -> serde_json::Value {
    let member_types = vec![-1i32; members.len()];
    serde_json::json!({
        "clientId": now_ms,
        "gname": gname,
        "gdesc": serde_json::Value::Null,
        "members": members,
        "memberTypes": member_types,
        "nameChanged": name_changed,
        "createLink": 1,
        "clientLang": client_lang,
        "imei": imei,
        "groupType": 1,
    })
}

fn build_update_group_info_params(
    grid: &str,
    gname: &str,
    gdesc: Option<&str>,
    imei: &str,
) -> serde_json::Value {
    let mut params = serde_json::Map::new();
    params.insert("grid".into(), serde_json::json!(grid));
    params.insert("gname".into(), serde_json::json!(gname));
    if let Some(desc) = gdesc {
        params.insert("gdesc".into(), serde_json::json!(desc));
    }
    params.insert("imei".into(), serde_json::json!(imei));
    serde_json::Value::Object(params)
}

fn parse_group_link_detail(val: serde_json::Value) -> Result<GroupLinkDetail> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(GroupLinkDetail::default());
    };
    if let Some(obj) = parsed.as_object()
        && obj.is_empty()
    {
        return Ok(GroupLinkDetail::default());
    }
    Ok(serde_json::from_value(parsed)?)
}

fn val_to_string(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn parse_group_history(
    self_uid: &str,
    val: serde_json::Value,
) -> Result<GetGroupChatHistoryResponse> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(GetGroupChatHistoryResponse::default());
    };
    let last_action_id = parsed
        .get("lastActionId")
        .map(val_to_string)
        .unwrap_or_default();
    let last_action_id_other = parsed
        .get("lastActionIdOther")
        .map(val_to_string)
        .unwrap_or_default();
    let more = parsed
        .get("more")
        .and_then(|v| match v {
            serde_json::Value::Number(n) => n.as_i64(),
            serde_json::Value::String(s) => s.trim().parse::<i64>().ok(),
            serde_json::Value::Bool(b) => Some(i64::from(*b)),
            _ => None,
        })
        .unwrap_or(0) as i32;

    let raw_items = parsed
        .get("groupMsgs")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let (messages, undos, deletes) =
        split_raw_messages(self_uid, raw_items, ThreadType::Group, "group_history");

    Ok(GetGroupChatHistoryResponse {
        last_action_id,
        last_action_id_other,
        more,
        messages,
        undos,
        deletes,
    })
}

fn parse_pending_group_members(val: serde_json::Value) -> Result<Vec<PendingGroupMember>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(Vec::new());
    };
    let arr_opt = parsed.as_array().or_else(|| {
        ["users", "members", "pendingMems", "data"]
            .iter()
            .find_map(|k| parsed.get(*k).and_then(|v| v.as_array()))
    });
    let Some(arr) = arr_opt else {
        return Ok(Vec::new());
    };
    Ok(arr
        .iter()
        .filter(|v| !v.is_null())
        .filter_map(|item| match serde_json::from_value::<PendingGroupMember>(item.clone()) {
            Ok(m) => Some(m),
            Err(err) => {
                tracing::warn!(error = %err, "Skipping malformed PendingGroupMember entry");
                None
            }
        })
        .collect())
}

fn parse_blocked_group_members(val: serde_json::Value) -> Result<BlockedGroupMembersResponse> {
    #[derive(Default, serde::Deserialize)]
    struct HasMoreFlag {
        #[serde(rename = "hasMore", alias = "has_more", default, deserialize_with = "de_bool_from_any")]
        has_more: bool,
    }
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(BlockedGroupMembersResponse::default());
    };
    let arr_opt = parsed.as_array().or_else(|| {
        ["blocked_members", "blockedMems", "members", "users"]
            .iter()
            .find_map(|k| parsed.get(*k).and_then(|v| v.as_array()))
    });
    let blocked_members = arr_opt
        .map(|arr| {
            arr.iter()
                .filter(|v| !v.is_null())
                .filter_map(|item| match serde_json::from_value::<GroupMember>(item.clone()) {
                    Ok(m) => Some(m),
                    Err(err) => {
                        tracing::warn!(error = %err, "Skipping malformed blocked GroupMember");
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let has_more = serde_json::from_value::<HasMoreFlag>(parsed)
        .map(|f| f.has_more)
        .unwrap_or(false);
    Ok(BlockedGroupMembersResponse {
        blocked_members,
        has_more,
    })
}

fn pick_group_or_poll_base(map: &ZpwServiceMap) -> Result<&str> {
    map.group
        .first()
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            map.group_poll
                .first()
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| ZaloError::api(None, "Missing group/group_poll endpoint in zpw_service_map_v3"))
}

fn build_add_poll_options_params(
    poll_id: i64,
    new_options: &[&str],
    voted_option_ids: &[i64],
) -> Result<serde_json::Value> {
    let options_payload: Vec<serde_json::Value> = new_options
        .iter()
        .map(|opt| serde_json::json!({ "content": opt, "voted": false }))
        .collect();
    Ok(serde_json::json!({
        "poll_id": poll_id,
        "new_options": serde_json::to_string(&options_payload)?,
        "voted_option_ids": voted_option_ids,
    }))
}

fn build_delete_group_invitations_params(
    cleaned_group_ids: &[&str],
    block: bool,
) -> Result<serde_json::Value> {
    let inv_objs: Vec<serde_json::Value> = cleaned_group_ids
        .iter()
        .map(|id| serde_json::json!({ "grid": id }))
        .collect();
    Ok(serde_json::json!({
        "invitations": serde_json::to_string(&inv_objs)?,
        "block": i32::from(block),
    }))
}

fn append_unique_group_members(
    dst: &mut Vec<GroupMember>,
    seen_ids: &mut HashSet<String>,
    incoming: Vec<GroupMember>,
) {
    for member in incoming {
        let key = member.id.trim();
        if key.is_empty() {
            if !dst.contains(&member) {
                dst.push(member);
            }
        } else if seen_ids.insert(key.to_string()) {
            dst.push(member);
        }
    }
}

fn merge_group_link_info_page(
    acc: &mut GroupLinkInfo,
    page: GroupLinkInfo,
    seen_admins: &mut HashSet<String>,
    seen_mems: &mut HashSet<String>,
) {
    for admin_id in page.admin_ids {
        let trimmed = admin_id.trim();
        if !trimmed.is_empty()
            && !acc.admin_ids.iter().any(|existing| existing.trim() == trimmed)
        {
            acc.admin_ids.push(admin_id);
        }
    }
    append_unique_group_members(&mut acc.admins, seen_admins, page.admins);
    append_unique_group_members(&mut acc.current_mems, seen_mems, page.current_mems);
    acc.has_more_member = page.has_more_member;
}

fn parse_group_link_info(val: serde_json::Value) -> Result<GroupLinkInfo> {
    let Some(mut parsed) = parse_value_if_json_str(val)? else {
        return Err(ZaloError::api(
            None,
            "Group invite link returned empty data",
        ));
    };
    if parsed.get("groupId").is_none()
        && parsed.get("group_id").is_none()
        && let Some(inner) = parsed.get("data").cloned()
        && let Some(unwrapped) = parse_value_if_json_str(inner)?
    {
        parsed = unwrapped;
    }
    let info: GroupLinkInfo = serde_json::from_value(parsed)?;
    if info.group_id.trim().is_empty() {
        return Err(ZaloError::api(
            None,
            "Group invite link returned empty group_id",
        ));
    }
    Ok(info)
}

fn parse_group_invitations(val: serde_json::Value) -> Result<GroupInvitationsResponse> {
    #[derive(Default, serde::Deserialize)]
    struct HasMoreFlag {
        #[serde(rename = "hasMore", alias = "has_more", default, deserialize_with = "de_bool_from_any")]
        has_more: bool,
    }
    let Some(mut parsed) = parse_value_if_json_str(val)? else {
        return Ok(GroupInvitationsResponse::default());
    };
    if parsed.get("invs").is_none()
        && parsed.get("invitations").is_none()
        && parsed.get("groupInvs").is_none()
        && !parsed.is_array()
        && let Some(inner) = parsed.get("data").cloned()
        && let Some(unwrapped) = parse_value_if_json_str(inner)?
    {
        parsed = unwrapped;
    }
    let arr_opt = parsed.as_array().or_else(|| {
        ["invs", "invitations", "groupInvs", "data"]
            .iter()
            .find_map(|k| parsed.get(*k).and_then(|v| v.as_array()))
    });
    let invitations = arr_opt
        .map(|arr| {
            arr.iter()
                .filter(|v| !v.is_null())
                .filter_map(parse_group_invitation_item)
                .collect()
        })
        .unwrap_or_default();
    let has_more = serde_json::from_value::<HasMoreFlag>(parsed)
        .map(|f| f.has_more)
        .unwrap_or(false);
    Ok(GroupInvitationsResponse {
        invitations,
        has_more,
        extra: Default::default(),
    })
}

fn parse_group_invitation_item(item: &serde_json::Value) -> Option<GroupInvitationItem> {
    if !item.is_object() {
        return None;
    }
    let mut parsed_item: GroupInvitationItem = match serde_json::from_value(item.clone()) {
        Ok(inv) => inv,
        Err(err) => {
            tracing::warn!(error = %err, "Skipping malformed GroupInvitationItem");
            return None;
        }
    };
    let group_info_val = item.get("groupInfo").and_then(|v| match v {
        serde_json::Value::Object(_) => Some(v.clone()),
        serde_json::Value::String(s) if !s.trim().is_empty() => {
            serde_json::from_str::<serde_json::Value>(s.trim()).ok()
        }
        _ => None,
    });
    if let Some(ref gi) = group_info_val
        && let Some(gi_obj) = gi.as_object()
    {
        let gi_item = serde_json::from_value::<GroupInvitationItem>(gi.clone()).ok();
        if let Some(gi_parsed) = gi_item {
            if parsed_item.group_id.is_empty() && !gi_parsed.group_id.is_empty() {
                parsed_item.group_id = gi_parsed.group_id;
            }
            if parsed_item.name.is_empty() && !gi_parsed.name.is_empty() {
                parsed_item.name = gi_parsed.name;
            }
            if parsed_item.avt.is_empty() {
                if !gi_parsed.avt.is_empty() {
                    parsed_item.avt = gi_parsed.avt;
                } else if let Some(full_avt) = gi_obj.get("fullAvt").map(val_to_string)
                    && !full_avt.is_empty()
                {
                    parsed_item.avt = full_avt;
                }
            }
            if parsed_item.desc.is_empty() && !gi_parsed.desc.is_empty() {
                parsed_item.desc = gi_parsed.desc;
            }
            if parsed_item.total_member == 0 && gi_parsed.total_member != 0 {
                parsed_item.total_member = gi_parsed.total_member;
            }
        }
    }
    if parsed_item.inviter_info.is_none()
        && let Some(serde_json::Value::String(s)) = item.get("inviterInfo")
        && let Ok(parsed) = serde_json::from_str(s.trim())
    {
        parsed_item.inviter_info = Some(parsed);
    }
    if parsed_item.gr_creator_info.is_none()
        && let Some(serde_json::Value::String(s)) = item.get("grCreatorInfo")
        && let Ok(parsed) = serde_json::from_str(s.trim())
    {
        parsed_item.gr_creator_info = Some(parsed);
    }
    Some(parsed_item)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_history_splits_undos_and_deletes_and_skips_malformed() {
        let val = serde_json::json!({
            "lastActionId": 999,
            "lastActionIdOther": "888",
            "more": "1",
            "groupMsgs": [
                "bad-entry",
                {
                    "msgId": "101",
                    "cliMsgId": "102",
                    "msgType": "webchat",
                    "uidFrom": "20002",
                    "idTo": "90001",
                    "ts": 1700000001,
                    "content": "Hi group"
                },
                {
                    "msgId": "103",
                    "cliMsgId": "104",
                    "msgType": "chat.undo",
                    "uidFrom": "20002",
                    "idTo": "90001",
                    "ts": 1700000002,
                    "content": { "globalMsgId": 101, "cliMsgId": 102, "deleteMsg": 1, "srcId": 20002, "destId": 90001 }
                },
                {
                    "msgId": "105",
                    "cliMsgId": "106",
                    "msgType": "chat.delete",
                    "uidFrom": "20002",
                    "idTo": "90001",
                    "ts": 1700000003,
                    "content": [{ "clientDelMsgId": "102", "globalDelMsgId": "101", "type": 1 }]
                }
            ]
        });

        let hist = parse_group_history("10001", val).unwrap();
        assert_eq!(hist.last_action_id, "999");
        assert_eq!(hist.last_action_id_other, "888");
        assert_eq!(hist.more, 1);
        assert_eq!(hist.messages.len(), 1);
        assert_eq!(hist.undos.len(), 1);
        assert_eq!(hist.deletes.len(), 1);
        assert_eq!(hist.deletes[0].targets[0].global_del_msg_id, "101");
    }

    #[test]
    fn parses_pending_blocked_invitations_and_status_leniently() {
        assert_eq!(
            parse_status_response(serde_json::Value::Null).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!("")).unwrap(),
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
            parse_status_response(serde_json::json!(1)).unwrap(),
            StatusResponse { status: 1 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!({ "status": 1 })).unwrap(),
            StatusResponse { status: 1 }
        );

        let pending = parse_pending_group_members(serde_json::json!({
            "users": [
                null,
                { "uid": 30003, "dName": "Charlie", "avatar": "https://cdn/c.jpg" }
            ]
        }))
        .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "30003");
        assert_eq!(pending[0].display_name, "Charlie");

        let blocked = parse_blocked_group_members(serde_json::json!({
            "blocked_members": [
                "not-a-member",
                { "id": 40004, "dName": "BlockedUser" }
            ],
            "has_more": 1
        }))
        .unwrap();
        assert_eq!(blocked.blocked_members.len(), 1);
        assert_eq!(blocked.blocked_members[0].id, "40004");
        assert!(blocked.has_more);

        let invs = parse_group_invitations(serde_json::json!({
            "invs": [
                { "grid": 77777, "name": "Dev Group", "totalMember": "12" }
            ],
            "hasMore": "true"
        }))
        .unwrap();
        assert_eq!(invs.invitations.len(), 1);
        assert_eq!(invs.invitations[0].group_id, "77777");
        assert_eq!(invs.invitations[0].total_member, 12);
        assert!(invs.has_more);
    }

    #[test]
    fn poll_options_group_invitations_unwrapping_and_link_validation() {
        let poll_params = build_add_poll_options_params(42, &["Pho", "Bun"], &[1]).unwrap();
        let encoded_opts: Vec<serde_json::Value> =
            serde_json::from_str(poll_params["new_options"].as_str().unwrap()).unwrap();
        assert_eq!(
            encoded_opts,
            vec![
                serde_json::json!({ "content": "Pho", "voted": false }),
                serde_json::json!({ "content": "Bun", "voted": false }),
            ]
        );

        let del_params = build_delete_group_invitations_params(&["90001", "90002"], true).unwrap();
        let encoded_invs: Vec<serde_json::Value> =
            serde_json::from_str(del_params["invitations"].as_str().unwrap()).unwrap();
        assert_eq!(
            encoded_invs,
            vec![
                serde_json::json!({ "grid": "90001" }),
                serde_json::json!({ "grid": "90002" }),
            ]
        );
        assert_eq!(del_params["block"], 1);

        let nested_invs = parse_group_invitations(serde_json::json!({
            "invs": [
                {
                    "type": 2,
                    "expiredTs": "1700086400000",
                    "groupInfo": {
                        "groupId": "90001",
                        "name": "Rust VN",
                        "avt": "https://cdn/g.jpg",
                        "desc": "Group desc",
                        "totalMember": 55,
                        "type": 1
                    },
                    "inviterInfo": {
                        "userId": "20002",
                        "dName": "Alice",
                        "zaloName": "alice_z"
                    },
                    "grCreatorInfo": {
                        "uid": 10001,
                        "dName": "Creator"
                    }
                }
            ],
            "hasMore": false
        }))
        .unwrap();
        assert_eq!(nested_invs.invitations.len(), 1);
        let inv = &nested_invs.invitations[0];
        assert_eq!(inv.group_id, "90001");
        assert_eq!(inv.name, "Rust VN");
        assert_eq!(inv.avt, "https://cdn/g.jpg");
        assert_eq!(inv.desc, "Group desc");
        assert_eq!(inv.total_member, 55);
        assert_eq!(inv.inv_type, 2);
        assert_eq!(inv.expired_ts, 1_700_086_400_000);
        assert_eq!(inv.inviter_info.as_ref().unwrap().user_id, "20002");
        assert_eq!(inv.inviter_info.as_ref().unwrap().d_name, "Alice");
        assert_eq!(inv.gr_creator_info.as_ref().unwrap().user_id, "10001");

        assert!(parse_group_link_info(serde_json::Value::Null).is_err());
        assert!(parse_group_link_info(serde_json::json!({ "groupId": "" })).is_err());
        let link_ok = parse_group_link_info(serde_json::json!({
            "groupId": "88888",
            "name": "Valid Group"
        }))
        .unwrap();
        assert_eq!(link_ok.group_id, "88888");

        assert_eq!(
            parse_group_link_detail(serde_json::Value::Null).unwrap(),
            GroupLinkDetail::default()
        );
        assert_eq!(
            parse_group_link_detail(serde_json::json!("")).unwrap(),
            GroupLinkDetail::default()
        );
        assert_eq!(
            parse_group_link_detail(serde_json::json!({})).unwrap(),
            GroupLinkDetail::default()
        );
        let detail = parse_group_link_detail(serde_json::json!({
            "link": "https://zalo.me/g/xyz",
            "enabled": 1,
            "expiration_date": 1800000000
        }))
        .unwrap();
        assert!(detail.enabled);
        assert_eq!(detail.link, "https://zalo.me/g/xyz");

        let upd = build_update_group_info_params("90001", "Rust", Some("Group desc"), "imei-1");
        assert_eq!(upd["grid"], "90001");
        assert_eq!(upd["gname"], "Rust");
        assert_eq!(upd["gdesc"], "Group desc");
        assert_eq!(upd["imei"], "imei-1");

        assert_eq!(
            crate::api::image_mime_for_filename("avatar.png"),
            "image/png"
        );
        assert_eq!(
            crate::api::image_mime_for_filename("avatar.WEBP"),
            "image/webp"
        );
        assert_eq!(
            crate::api::image_mime_for_filename("avatar.jpg"),
            "image/jpeg"
        );
    }

    #[tokio::test]
    async fn community_and_getgi_v2_endpoints_roundtrip_over_http() {
        use crate::auth::ZaloSession;
        use crate::models::{LoginInfo, ServerInfo};
        use crate::version::ApiVersionInfo;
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
            for _ in 0..5 {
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

                let reply = match path {
                    "/api/group/upgrade/community" => serde_json::json!({ "status": 0 }),
                    "/api/group/quota/community" => serde_json::json!({
                        "quota": 5,
                        "remaining": 3,
                        "used": 2,
                        "maxMember": 1000,
                        "isAllow": 1
                    }),
                    "/api/group/quota/members-comm" => serde_json::json!({
                        "quota": 1000,
                        "remaining": 950,
                        "used": 50,
                        "max_member": 1000,
                        "allow": true
                    }),
                    "/api/group/getgi/v2" => serde_json::json!({
                        "groupId": "90001",
                        "name": "Big Community",
                        "totalMember": 250,
                        "hasMoreMember": 1,
                        "currentMems": [
                            { "id": "20002", "dName": "Member 20002" },
                            { "id": "20003", "dName": "Member 20003" }
                        ]
                    }),
                    other => panic!("unexpected path: {other}"),
                };
                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful.",
                    "data": reply,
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

        let mut session = ZaloSession {
            uid: "10001".into(),
            imei: "imei-comm".into(),
            secret_key: key_b64,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: LoginInfo::default(),
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        session.login_info.zpw_service_map_v3.group = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let upg = client.upgrade_group_to_community("g90001").await.unwrap();
        assert_eq!(upg.status, 0);

        let q_global = client.get_community_quota(None).await.unwrap();
        assert_eq!(q_global.quota, 5);
        assert_eq!(q_global.remaining, 3);
        assert!(q_global.allowed);

        let q_group = client.get_community_quota(Some("g90001")).await.unwrap();
        assert_eq!(q_group.max_member, 1000);

        let q_mem = client
            .check_community_member_quota("90001", "20002")
            .await
            .unwrap();
        assert_eq!(q_mem.remaining, 950);
        assert!(q_mem.allowed);

        let page = client.get_group_info_page("g90001", 2, 100).await.unwrap();
        assert_eq!(page.group_id, "90001");
        assert_eq!(page.total_member, 250);
        assert_eq!(page.has_more_member, 1);
        assert_eq!(page.current_mems.len(), 2);

        assert!(client.get_group_info_page("90001", 0, 100).await.is_err());
        assert!(client.check_community_member_quota("90001", "  ").await.is_err());

        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 5);
        assert_eq!(log[0].1["grId"], "90001");
        assert_eq!(log[0].1["language"], "vi");
        assert!(log[1].1["grId"].is_null());
        assert_eq!(log[2].1["grId"], "90001");
        assert_eq!(log[3].1["uid"], "20002");
        assert_eq!(log[4].1["grid"], "90001");
        assert_eq!(log[4].1["avatar_size"], 160);
        assert_eq!(log[4].1["member_avatar_size"], 160);
        assert_eq!(log[4].1["mpage"], 2);
        assert_eq!(log[4].1["mcount"], 100);
        assert_eq!(log[4].1["imei"], "imei-comm");

        srv.abort();
    }

    #[tokio::test]
    async fn multi_group_invite_and_kickout_parse_and_roundtrip() {
        let map_from_msg = parse_multi_group_action_map(serde_json::json!({
            "grid_message_map": {
                "90001": { "error_code": 0, "error_message": "" },
                "90002": { "errorCode": 162, "errorMessage": "No permission" }
            }
        }))
        .unwrap();
        assert_eq!(map_from_msg["90001"].error_code, 0);
        assert_eq!(map_from_msg["90002"].error_code, 162);
        assert_eq!(map_from_msg["90002"].error_message, "No permission");

        let map_from_err_fallback = parse_multi_group_action_map(serde_json::json!({
            "grid_message_map": {},
            "grid_error_map": {
                "90003": 201
            }
        }))
        .unwrap();
        assert_eq!(map_from_err_fallback["90003"].error_code, 201);

        use crate::auth::ZaloSession;
        use crate::models::{LoginInfo, ServerInfo};
        use crate::version::ApiVersionInfo;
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
            for _ in 0..2 {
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

                let reply = match path {
                    "/api/group/invite/multi" => serde_json::json!({
                        "grid_message_map": {
                            "90001": { "error_code": 0, "error_message": "" },
                            "90002": { "error_code": 162, "error_message": "Blocked" }
                        }
                    }),
                    "/api/group/kickout/multi" => serde_json::json!({
                        "grid_message_map": {
                            "90001": { "error_code": 0, "error_message": "" }
                        }
                    }),
                    other => panic!("unexpected path: {other}"),
                };
                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful.",
                    "data": reply,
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

        let mut session = ZaloSession {
            uid: "10001".into(),
            imei: "imei-multi".into(),
            secret_key: key_b64,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: LoginInfo::default(),
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        session.login_info.zpw_service_map_v3.group = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let grids = vec!["g90001".to_string(), "90002".to_string()];
        let inv = client
            .invite_user_multi_groups(&grids, "20002", -1, 1, "vi")
            .await
            .unwrap();
        assert_eq!(inv["90001"].error_code, 0);
        assert_eq!(inv["90002"].error_code, 162);
        assert_eq!(inv["90002"].error_message, "Blocked");

        let kick = client
            .kickout_user_multi_groups(&["g90001".to_string()], "20002", 2)
            .await
            .unwrap();
        assert_eq!(kick["90001"].error_code, 0);

        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].1["grids"], serde_json::json!(["90001", "90002"]));
        assert_eq!(log[0].1["member"], "20002");
        assert_eq!(log[0].1["memberType"], -1);
        assert_eq!(log[0].1["srcInteraction"], 1);
        assert_eq!(log[0].1["clientLang"], "vi");
        assert_eq!(log[1].1["grids"], serde_json::json!(["90001"]));
        assert_eq!(log[1].1["member"], "20002");
        assert_eq!(log[1].1["srcInteraction"], 2);

        srv.abort();
    }

    #[test]
    fn build_create_group_params_matches_zalo_pc_schema() {
        let members = vec!["20002".to_string(), "30003".to_string()];
        let params =
            build_create_group_params(1_700_000_000_000, "My Group", 1, &members, "vi", "imei-1");
        assert_eq!(params["clientId"], 1_700_000_000_000i64);
        assert_eq!(params["gname"], "My Group");
        assert!(params["gdesc"].is_null());
        assert_eq!(params["members"], serde_json::json!(["20002", "30003"]));
        assert_eq!(params["memberTypes"], serde_json::json!([-1, -1]));
        assert!(params.get("membersTypes").is_none());
        assert_eq!(params["nameChanged"], 1);
        assert_eq!(params["createLink"], 1);
        assert_eq!(params["clientLang"], "vi");
        assert_eq!(params["imei"], "imei-1");
        assert_eq!(params["groupType"], 1);
        assert!(params.get("zsource").is_none());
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

        let err_obj = parse_status_response(serde_json::json!({
            "error_code": 162,
            "error_message": "Denied"
        }))
        .unwrap_err();
        assert_eq!(err_obj.api_code(), Some(162));

        let err_str = parse_status_response(serde_json::json!(
            "{\"error_code\": 201, \"error_message\": \"Failed\"}"
        ))
        .unwrap_err();
        assert_eq!(err_str.api_code(), Some(201));
    }

    #[tokio::test]
    async fn get_group_info_by_link_paginates_merges_and_join_accepts_non_object_data() {
        use crate::auth::ZaloSession;
        use crate::models::{LoginInfo, ServerInfo};
        use crate::version::ApiVersionInfo;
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
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    continue;
                }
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
                cap_srv.lock().unwrap().push((path.to_string(), dec_json.clone()));

                let link = dec_json["link"].as_str().unwrap_or("");
                let mpage = dec_json["mpage"].as_u64().unwrap_or(1);
                let reply = match path {
                    "/api/group/link/ginfo" => match (link, mpage) {
                        ("https://zalo.me/g/two-pages", 1) => serde_json::json!({
                            "groupId": "90001",
                            "name": "Link Group",
                            "totalMember": 3,
                            "adminIds": ["1"],
                            "admins": [{ "id": "1", "dName": "Admin1" }],
                            "currentMems": [
                                { "id": "1", "dName": "Admin1" },
                                { "id": "2", "dName": "Bob" }
                            ],
                            "hasMoreMember": true
                        }),
                        ("https://zalo.me/g/two-pages", 2) => serde_json::json!({
                            "groupId": "90001",
                            "name": "Link Group",
                            "totalMember": 3,
                            "adminIds": ["1", "3"],
                            "admins": [
                                { "id": "1", "dName": "Admin1" },
                                { "id": "3", "dName": "Admin2" }
                            ],
                            "currentMems": [
                                { "id": "2", "dName": "Bob" },
                                { "id": "4", "dName": "Cara" }
                            ],
                            "hasMoreMember": false
                        }),
                        ("https://zalo.me/g/capped", page) => serde_json::json!({
                            "groupId": "90002",
                            "name": "Capped Group",
                            "totalMember": 500,
                            "admins": [{ "id": "1", "dName": "Admin1" }],
                            "currentMems": [{ "id": format!("m{page}"), "dName": format!("Member {page}") }],
                            "hasMoreMember": true
                        }),
                        other => panic!("unexpected ginfo request: {other:?}"),
                    },
                    "/api/group/link/join" => {
                        if link == "https://zalo.me/g/join-false" {
                            serde_json::json!(false)
                        } else {
                            serde_json::json!("ok")
                        }
                    }
                    other => panic!("unexpected path: {other}"),
                };
                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful.",
                    "data": reply,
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

        let mut session = ZaloSession {
            uid: "10001".into(),
            imei: "imei-ginfo".into(),
            secret_key: key_b64,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: LoginInfo::default(),
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        session.login_info.zpw_service_map_v3.group = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let info = client
            .get_group_info_by_link("https://zalo.me/g/two-pages")
            .await
            .unwrap();
        assert_eq!(info.group_id, "90001");
        assert!(!info.has_more_member);
        assert_eq!(info.admin_ids, vec!["1", "3"]);
        let admin_ids: Vec<&str> = info.admins.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(admin_ids, vec!["1", "3"]);
        let mem_ids: Vec<&str> = info.current_mems.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(mem_ids, vec!["1", "2", "4"]);

        let capped = client
            .get_group_info_by_link("https://zalo.me/g/capped")
            .await
            .unwrap();
        assert_eq!(capped.group_id, "90002");
        assert!(capped.has_more_member);
        assert_eq!(capped.admins.len(), 1);
        assert_eq!(capped.current_mems.len(), 20);
        assert_eq!(capped.current_mems[0].id, "m1");
        assert_eq!(capped.current_mems[19].id, "m20");

        assert_eq!(
            client
                .join_group_by_link("https://zalo.me/g/join-false")
                .await
                .unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            client
                .join_group_by_link("https://zalo.me/g/join-ok")
                .await
                .unwrap(),
            StatusResponse { status: 0 }
        );

        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 24);
        assert_eq!(log[0].1["avatar_size"], 160);
        assert_eq!(log[0].1["member_avatar_size"], 160);
        assert_eq!(log[0].1["mpage"], 1);
        assert_eq!(log[1].1["mpage"], 2);
        assert_eq!(log[2].1["mpage"], 1);
        assert_eq!(log[21].1["mpage"], 20);

        srv.abort();
    }
}
