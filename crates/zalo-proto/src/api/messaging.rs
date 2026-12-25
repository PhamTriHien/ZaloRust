use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::Utc;
use flate2::{Compression, write::ZlibEncoder};
use http::{HeaderMap, HeaderValue};
use md5::{Digest, Md5};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use crate::client::ZaloClient;
use crate::crypto;
use crate::error::{Result, ZaloError};
use crate::models::{
    AddReactionResponse, AttachmentInput, CLOUD_MSG_SRC_RETRY_API, CLOUD_MSG_SRC_UNKNOWN,
    CloudBatchMessagesResponse, DeleteMessageEvent,
    DeleteMessageTarget, DestType, ForwardLocationInfo, ForwardMessageFail, ForwardMessageInput,
    ForwardMessagePayload, ForwardMessageResponse, ForwardMessageSuccess, GetCloudMessageOptions,
    GetCloudMessageResponse, ImportantMessagesPage, MessageDeliveryStatus, MessageEffectInfo,
    OutgoingMention, OutgoingMessage, OutgoingStyle, ParsedLink, ParsedLinkResponse,
    PhotoStickerSendOptions, QuickMessageUploadedPhoto, ReactionBatchEntry, ReactionKind,
    ReactionTarget, ReceiptMessageParam, SeasonalEffectInfo, SendLinkOptions, SendLinkResponse,
    SendMessageQuote, SendMessageResponse, SendMessageResult, StatusResponse, SyncMediaActionItem,
    ThreadType, TranslateAutoMsgInput, TranslateSuggestMsgInput, UndoEvent, UndoTarget,
    UploadAttachmentResult, UploadDoneData, UploadedAttachmentResult, UploadedFile,
    UploadedImage, UploadedVideoResult, UploadedVoiceResult, Urgency, ZaloMessage, ZpwServiceMap,
    build_no_border_sticker_properties, de_i32_from_any, de_i64_from_any, de_opt_string_from_any,
    de_string_from_any, forward_msg_type, get_client_message_type, split_raw_messages,
};
pub use crate::models::{
    QuoteInput, SUPPORTED_TRANSLATE_LANGS, TranslateSetting, UploadCancelFlag,
};

const MAX_MESSAGES_PER_SEND: usize = 50;
const UPLOAD_WS_TIMEOUT: Duration = Duration::from_secs(300);
const UPLOAD_CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(50);
const CLOUD_BATCH_CHUNK_SIZE: usize = 20;
const UPLOAD_CHUNK_RETRY_DELAYS_MS: [u64; 2] = [250, 750];
const DEFAULT_VOICECALL_BASE: &str = "https://voicecall-wpa.zaloapp.com";

/// Byte-level progress callback `(uploaded_bytes, total_bytes)` invoked after each uploaded chunk.
pub type UploadProgressCallback = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// Normalized progress callback `0.0..=1.0` invoked while uploading attachments in [`ZaloClient::send_message_with_progress`].
pub type SendProgressCallback = Arc<dyn Fn(f32) + Send + Sync>;

/// Result of [`ZaloClient::send_message_with_partial_progress`], preserving any
/// already-delivered text or attachment items alongside a later failure.
#[derive(Debug)]
pub struct SendMessagePartialOutcome {
    pub response: SendMessageResponse,
    pub attachment_slots: Vec<Option<UploadedAttachmentResult>>,
    pub error: Option<ZaloError>,
}

impl ZaloClient {
    /// Sends a message (text, styled text, mentions, quote, and/or attachments/GIFs) to a thread.
    pub async fn send_message(
        &self,
        message: &OutgoingMessage,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<SendMessageResponse> {
        self.send_message_with_progress(message, thread_id, thread_type, None, None)
            .await
    }

    /// Sends a message with optional normalized weighted progress `0.0..=1.0` and cancellation support.
    pub async fn send_message_with_progress(
        &self,
        message: &OutgoingMessage,
        thread_id: &str,
        thread_type: ThreadType,
        progress: Option<SendProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> Result<SendMessageResponse> {
        let outcome = self
            .send_message_with_partial_progress(message, thread_id, thread_type, progress, cancel)
            .await;
        if let Some(err) = outcome.error {
            return Err(err);
        }
        Ok(outcome.response)
    }

    /// Sends a message and returns partial delivery state (text and per-attachment slots) even if a later step fails.
    pub async fn send_message_with_partial_progress(
        &self,
        message: &OutgoingMessage,
        thread_id: &str,
        thread_type: ThreadType,
        progress: Option<SendProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> SendMessagePartialOutcome {
        self.send_message_with_partial_progress_and_layout(
            message,
            thread_id,
            thread_type,
            None,
            progress,
            cancel,
        )
        .await
    }

    /// Sends a message with an optional pre-allocated positive `group_layout_id` shared across multi-photo albums.
    pub async fn send_message_with_partial_progress_and_layout(
        &self,
        message: &OutgoingMessage,
        thread_id: &str,
        thread_type: ThreadType,
        group_layout_id: Option<i64>,
        progress: Option<SendProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> SendMessagePartialOutcome {
        let slot_count = message.attachments.len();
        let fail_early = |err: ZaloError| SendMessagePartialOutcome {
            response: SendMessageResponse::default(),
            attachment_slots: vec![None; slot_count],
            error: Some(err),
        };
        if thread_id.trim().is_empty() {
            return fail_early(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        if message.msg.is_empty() && message.attachments.is_empty() {
            return fail_early(ZaloError::InvalidArgument("Missing message content".into()));
        }
        if let Err(err) = check_upload_cancelled(cancel.as_ref()) {
            return fail_early(err);
        }

        let sharefile = &self.server_info().settings.features.sharefile;
        if sharefile.max_file > 0 && message.attachments.len() as i64 > sharefile.max_file {
            return fail_early(ZaloError::InvalidArgument(format!(
                "Exceed maximum file count of {}",
                sharefile.max_file
            )));
        }

        let mut response = SendMessageResponse::default();

        if !message.attachments.is_empty() {
            let first_ext = attachment_extension(&message.attachments[0]);
            let is_single = message.attachments.len() == 1;
            let can_be_desc = is_single
                && matches!(first_ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "bmp");

            let mut attach_msg = message.msg.as_str();
            let mut attach_mentions: Option<&[OutgoingMention]> = Some(&message.mentions);
            let mut attach_styles: &[OutgoingStyle] = if can_be_desc {
                &message.styles
            } else {
                &[]
            };
            let mut sent_separate_text = false;

            if (!can_be_desc && !message.msg.is_empty())
                || (!message.msg.is_empty() && message.quote.is_some())
            {
                match self.send_text_message(message, thread_id, thread_type).await {
                    Ok(text_res) => {
                        response.message = Some(text_res);
                        attach_msg = "";
                        attach_mentions = None;
                        attach_styles = &[];
                        sent_separate_text = true;
                    }
                    Err(err) => {
                        return SendMessagePartialOutcome {
                            response,
                            attachment_slots: vec![None; slot_count],
                            error: Some(err),
                        };
                    }
                }
            }

            let att_client_id = message
                .client_id
                .map(|id| if sent_separate_text { id + 1 } else { id });
            let attach_quote = if sent_separate_text {
                None
            } else {
                message.quote.as_ref()
            };
            let (slots, err) = self
                .send_attachments_bundle(
                    &message.attachments,
                    attach_msg,
                    attach_mentions,
                    attach_styles,
                    attach_quote,
                    message.ttl.unwrap_or(0),
                    message.urgency,
                    att_client_id,
                    group_layout_id,
                    thread_id,
                    thread_type,
                    progress,
                    cancel,
                )
                .await;
            response.attachment = slots.iter().flatten().cloned().collect();
            return SendMessagePartialOutcome {
                response,
                attachment_slots: slots,
                error: err,
            };
        }

        match self.send_text_message(message, thread_id, thread_type).await {
            Ok(text_res) => {
                if let Some(ref pg) = progress {
                    pg(1.0);
                }
                response.message = Some(text_res);
                SendMessagePartialOutcome {
                    response,
                    attachment_slots: Vec::new(),
                    error: None,
                }
            }
            Err(err) => SendMessagePartialOutcome {
                response,
                attachment_slots: Vec::new(),
                error: Some(err),
            },
        }
    }

    async fn send_text_message(
        &self,
        message: &OutgoingMessage,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<SendMessageResult> {
        let client_id = message
            .client_id
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let (params, has_mentions) =
            build_send_text_message_params(message, thread_id, thread_type, client_id, self.imei())?;

        let url_str = match (thread_type, message.quote.is_some(), has_mentions) {
            (ThreadType::User, true, _) => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                format!("{base}/api/message/quote")
            }
            (ThreadType::User, false, _) => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                format!("{base}/api/message/sms")
            }
            (ThreadType::Group, true, _) => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                format!("{base}/api/group/quote")
            }
            (ThreadType::Group, false, true) => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                format!("{base}/api/group/mention")
            }
            (ThreadType::Group, false, false) => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                format!("{base}/api/group/sendmsg")
            }
        };

        self.post_encrypted_json(&url_str, &params, &[("nretry", "0")])
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_attachments_bundle(
        &self,
        attachments: &[AttachmentInput],
        msg: &str,
        mentions: Option<&[OutgoingMention]>,
        styles: &[OutgoingStyle],
        quote: Option<&QuoteInput>,
        ttl: u64,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
        explicit_group_layout_id: Option<i64>,
        thread_id: &str,
        thread_type: ThreadType,
        progress: Option<SendProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> (Vec<Option<UploadedAttachmentResult>>, Option<ZaloError>) {
        let mut ordered_slots: Vec<Option<UploadedAttachmentResult>> = vec![None; attachments.len()];
        let mut gif_files: Vec<(usize, AttachmentInput)> = Vec::new();
        let mut non_gif_indices: Vec<usize> = Vec::new();
        let mut non_gif_files: Vec<AttachmentInput> = Vec::new();
        for (orig_idx, item) in attachments.iter().enumerate() {
            if attachment_extension(item) == "gif" {
                gif_files.push((orig_idx, item.clone()));
            } else {
                non_gif_indices.push(orig_idx);
                non_gif_files.push(item.clone());
            }
        }

        let mut non_gif_total_bytes = 0u64;
        let mut gif_sizes = Vec::with_capacity(gif_files.len());
        let mut gif_total_bytes = 0u64;
        if progress.is_some() {
            for item in &non_gif_files {
                match attachment_byte_len(item).await {
                    Ok(sz) => non_gif_total_bytes = non_gif_total_bytes.saturating_add(sz),
                    Err(err) => return (ordered_slots, Some(err)),
                }
            }
            for (_, gif) in &gif_files {
                match attachment_byte_len(gif).await {
                    Ok(sz) => {
                        gif_sizes.push(sz);
                        gif_total_bytes = gif_total_bytes.saturating_add(sz);
                    }
                    Err(err) => return (ordered_slots, Some(err)),
                }
            }
        }
        let total_bundle_bytes = non_gif_total_bytes.saturating_add(gif_total_bytes);

        let uploaded = if non_gif_files.is_empty() {
            Vec::new()
        } else {
            let upload_progress = progress.as_ref().map(|pg| {
                let pg = Arc::clone(pg);
                Arc::new(move |done: u64, sub_total: u64| {
                    let denom = if total_bundle_bytes > 0 {
                        total_bundle_bytes
                    } else {
                        sub_total
                    };
                    if denom > 0 {
                        let pct = ((done as f64) / (denom as f64)).clamp(0.0, 1.0) as f32;
                        pg(pct);
                    }
                }) as UploadProgressCallback
            });
            match self
                .upload_attachment_with_progress_cancel(
                    &non_gif_files,
                    thread_id,
                    thread_type,
                    upload_progress,
                    cancel.clone(),
                )
                .await
            {
                Ok(items) => items,
                Err(err) => return (ordered_slots, Some(err)),
            }
        };

        let image_count = uploaded
            .iter()
            .filter(|u| matches!(u, UploadAttachmentResult::Image(_)))
            .count();
        let has_quote = quote.is_some();
        let is_multi_image = image_count > 1;
        let is_multi_file = non_gif_files.len() > 1;
        let base_client_id = client_id.unwrap_or_else(|| Utc::now().timestamp_millis());
        let group_layout_id = explicit_group_layout_id
            .filter(|&id| id > 0)
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let group_layout_id_str = group_layout_id.to_string();
        let mut index_in_group = 0usize;
        let mut item_offset = 0i64;
        let mut sent_any = false;

        for (&orig_idx, item) in non_gif_indices.iter().zip(&uploaded) {
            if let Err(err) = check_upload_cancelled(cancel.as_ref()) {
                return (ordered_slots, Some(err));
            }
            let item_client_id = base_client_id + item_offset;
            item_offset += 1;
            let item_quote = if !sent_any { quote } else { None };
            let send_res = match item {
                UploadAttachmentResult::Image(img) => {
                    let mention_slice = if !is_multi_file && !has_quote {
                        mentions
                    } else {
                        None
                    };
                    let style_slice = if !is_multi_file && !has_quote && !msg.is_empty() {
                        styles
                    } else {
                        &[]
                    };
                    let layout_info = if is_multi_image {
                        let info = Some((group_layout_id_str.as_str(), index_in_group, image_count));
                        index_in_group += 1;
                        info
                    } else {
                        None
                    };
                    self.send_uploaded_image_inner(
                        img,
                        msg,
                        thread_id,
                        thread_type,
                        ttl,
                        mention_slice,
                        urgency,
                        Some(item_client_id),
                        layout_info,
                        item_quote,
                        style_slice,
                    )
                    .await
                }
                UploadAttachmentResult::Video(f) | UploadAttachmentResult::Others(f) => {
                    self.send_uploaded_file_with_quote(
                        f,
                        thread_id,
                        thread_type,
                        ttl,
                        urgency,
                        Some(item_client_id),
                        item_quote,
                    )
                    .await
                }
            };
            match send_res {
                Ok(res) => {
                    ordered_slots[orig_idx] = Some(res);
                    sent_any = true;
                }
                Err(err) => return (ordered_slots, Some(err)),
            }
        }

        let mut gif_prefix = non_gif_total_bytes;
        for (idx, (orig_idx, gif)) in gif_files.iter().enumerate() {
            if let Err(err) = check_upload_cancelled(cancel.as_ref()) {
                return (ordered_slots, Some(err));
            }
            let item_client_id = base_client_id + item_offset;
            item_offset += 1;
            let item_quote = if !sent_any { quote } else { None };
            let gif_progress = progress.as_ref().map(|pg| {
                let pg = Arc::clone(pg);
                let prefix = gif_prefix;
                Arc::new(move |done: u64, gif_len: u64| {
                    let denom = if total_bundle_bytes > 0 {
                        total_bundle_bytes
                    } else {
                        gif_len
                    };
                    if denom > 0 {
                        let pct = ((prefix.saturating_add(done) as f64) / (denom as f64))
                            .clamp(0.0, 1.0) as f32;
                        pg(pct);
                    }
                }) as UploadProgressCallback
            });
            match self
                .send_gif_with_thumb_inner(
                    gif,
                    None,
                    msg,
                    thread_id,
                    thread_type,
                    ttl,
                    urgency,
                    Some(item_client_id),
                    gif_progress,
                    cancel.clone(),
                    item_quote,
                )
                .await
            {
                Ok(res) => {
                    ordered_slots[*orig_idx] = Some(res);
                    sent_any = true;
                }
                Err(err) => return (ordered_slots, Some(err)),
            }
            if let Some(sz) = gif_sizes.get(idx) {
                gif_prefix = gif_prefix.saturating_add(*sz);
            }
        }

        (ordered_slots, None)
    }

    /// Uploads one or more attachments (images, mp4 videos, or files) in chunks.
    ///
    /// Videos and generic files await the asynchronous WebSocket `file_done` callback.
    pub async fn upload_attachment(
        &self,
        sources: &[AttachmentInput],
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<Vec<UploadAttachmentResult>> {
        self.upload_attachment_with_progress_cancel(sources, thread_id, thread_type, None, None)
            .await
    }

    /// Uploads one or more attachments in chunks, reporting `(uploaded_bytes, total_bytes)` on each chunk.
    pub async fn upload_attachment_with_progress(
        &self,
        sources: &[AttachmentInput],
        thread_id: &str,
        thread_type: ThreadType,
        progress: Option<UploadProgressCallback>,
    ) -> Result<Vec<UploadAttachmentResult>> {
        self.upload_attachment_with_progress_cancel(sources, thread_id, thread_type, progress, None)
            .await
    }

    /// Uploads one or more attachments in chunks with optional byte-level progress and cancellation support.
    pub async fn upload_attachment_with_progress_cancel(
        &self,
        sources: &[AttachmentInput],
        thread_id: &str,
        thread_type: ThreadType,
        progress: Option<UploadProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> Result<Vec<UploadAttachmentResult>> {
        self.upload_attachment_inner(
            sources,
            thread_id,
            thread_type,
            false,
            None,
            false,
            progress,
            cancel,
        )
        .await
    }

    /// Uploads files verbatim via `asyncfile/upload` without server-side image transcoding,
    /// preserving alpha transparency and animation frames for `.webp`/`.png` stickers.
    pub async fn upload_raw_file_with_progress_cancel(
        &self,
        sources: &[AttachmentInput],
        thread_id: &str,
        thread_type: ThreadType,
        progress: Option<UploadProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> Result<Vec<UploadAttachmentResult>> {
        self.upload_attachment_inner(
            sources,
            thread_id,
            thread_type,
            false,
            None,
            true,
            progress,
            cancel,
        )
        .await
    }

    /// Uploads one or more E2EE-encrypted attachments in chunks with optional `eeType`,
    /// byte-level progress, and cancellation support.
    ///
    /// Skips image header dimension detection since encrypted ciphertext is not a plain image.
    pub async fn upload_attachment_e2ee_with_progress_cancel(
        &self,
        sources: &[AttachmentInput],
        thread_id: &str,
        thread_type: ThreadType,
        ee_type: Option<&str>,
        progress: Option<UploadProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> Result<Vec<UploadAttachmentResult>> {
        self.upload_attachment_inner(
            sources,
            thread_id,
            thread_type,
            true,
            ee_type,
            false,
            progress,
            cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_attachment_inner(
        &self,
        sources: &[AttachmentInput],
        thread_id: &str,
        thread_type: ThreadType,
        is_e2ee: bool,
        ee_type: Option<&str>,
        force_raw_file: bool,
        progress: Option<UploadProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> Result<Vec<UploadAttachmentResult>> {
        check_upload_cancelled(cancel.as_ref())?;
        if sources.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing upload sources".into()));
        }
        if thread_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }

        let sharefile = &self.server_info().settings.features.sharefile;
        if sharefile.max_file > 0 && sources.len() as i64 > sharefile.max_file {
            return Err(ZaloError::InvalidArgument(format!(
                "Exceed maximum file count of {}",
                sharefile.max_file
            )));
        }
        if sharefile.chunk_size_file <= 0 {
            return Err(ZaloError::InvalidArgument(
                "server_info.settings.features.sharefile.chunk_size_file must be > 0".into(),
            ));
        }
        let chunk_size = sharefile.chunk_size_file as usize;
        let file_max_mb = (sharefile.max_size_share_file_v3 > 0)
            .then_some((sharefile.max_size_share_file_v3, "File"));

        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let is_group = thread_type == ThreadType::Group;
        let scope = if is_group { "group" } else { "message" };
        let type_param = if is_group { "11" } else { "2" };

        let total_bytes_all = if progress.is_some() {
            let mut sum = 0u64;
            for src in sources {
                sum = sum.saturating_add(attachment_byte_len(src).await?);
            }
            sum
        } else {
            0
        };

        let base_client_id = Utc::now().timestamp_millis();
        let mut results = Vec::with_capacity(sources.len());
        let mut uploaded_prefix = 0u64;

        for (offset, source) in sources.iter().enumerate() {
            check_upload_cancelled(cancel.as_ref())?;
            let cur_client_id = base_client_id + offset as i64;
            let pre_ext = attachment_extension(source);
            if sharefile
                .restricted_ext_file
                .iter()
                .any(|restricted| restricted.eq_ignore_ascii_case(&pre_ext))
            {
                return Err(ZaloError::InvalidArgument(format!(
                    "File extension \"{pre_ext}\" is not allowed"
                )));
            }
            let (file_name, total_size, opt_w, opt_h) =
                prepare_attachment_stream(source, file_max_mb).await?;
            if total_size == 0 {
                return Err(ZaloError::InvalidArgument(format!(
                    "Cannot upload empty file: {file_name}"
                )));
            }

            let ext = file_extension(&file_name);
            if sharefile
                .restricted_ext_file
                .iter()
                .any(|restricted| restricted.eq_ignore_ascii_case(&ext))
            {
                return Err(ZaloError::InvalidArgument(format!(
                    "File extension \"{ext}\" is not allowed"
                )));
            }

            let is_image = matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "bmp");
            let use_photo_endpoint = is_image && !force_raw_file;
            let is_video = !force_raw_file && is_video_extension(&ext);
            let endpoint_suffix = if use_photo_endpoint {
                "photo_original/upload"
            } else {
                "asyncfile/upload"
            };
            let upload_url = format!("{file_base}/api/{scope}/{endpoint_suffix}");

            let (width, height) = if use_photo_endpoint {
                if is_e2ee {
                    (opt_w.unwrap_or(0), opt_h.unwrap_or(0))
                } else {
                    match (opt_w, opt_h) {
                        (Some(w), Some(h)) => (w, h),
                        _ => {
                            let detected = detect_attachment_image_dimensions(source).await;
                            (
                                opt_w.or_else(|| detected.map(|(w, _)| w)).unwrap_or(0),
                                opt_h.or_else(|| detected.map(|(_, h)| h)).unwrap_or(0),
                            )
                        }
                    }
                }
            } else {
                (0, 0)
            };

            let total_chunks = total_size.div_ceil(chunk_size as u64) as usize;

            let mut final_item: Option<UploadAttachmentResult> = None;
            let mut stream_file = match source {
                AttachmentInput::Path { path, .. } => Some(tokio::fs::File::open(path).await?),
                AttachmentInput::Bytes { .. } => None,
            };
            let mut md5_hasher = (!use_photo_endpoint).then(Md5::new);

            for chunk_idx in 0..total_chunks {
                check_upload_cancelled(cancel.as_ref())?;
                let start = (chunk_idx as u64).saturating_mul(chunk_size as u64);
                let end = ((chunk_idx as u64).saturating_add(1).saturating_mul(chunk_size as u64))
                    .min(total_size);
                let expected_len = (end - start) as usize;
                let slice = match (&mut stream_file, source) {
                    (Some(file), _) => read_file_chunk(file, expected_len).await?,
                    (None, AttachmentInput::Bytes { data, .. }) => {
                        data[start as usize..end as usize].to_vec()
                    }
                    (None, AttachmentInput::Path { .. }) => unreachable!(),
                };
                if let Some(hasher) = md5_hasher.as_mut() {
                    hasher.update(&slice);
                }

                let params = build_attachment_upload_chunk_params(
                    thread_id,
                    is_group,
                    total_chunks,
                    chunk_idx + 1,
                    &file_name,
                    cur_client_id,
                    total_size,
                    self.imei(),
                    is_e2ee,
                    ee_type,
                );

                let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
                let res_data: RawUploadResp = post_chunk_with_retry(cancel.as_ref(), || async {
                    let url = self.http.make_url(
                        &upload_url,
                        &[("type", type_param), ("params", &encrypted)],
                        true,
                    )?;
                    let part = Part::bytes(slice.clone())
                        .file_name(file_name.clone())
                        .mime_str("application/octet-stream")
                        .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
                    let form = Form::new().part("chunkContent", part);
                    let resp = self.http.post_multipart(url, form, None).await?;
                    self.http
                        .resolve_zalo_upload_json(resp, Some(self.secret_key()))
                        .await
                })
                .await?;
                if let Some(ref cb) = progress {
                    cb(uploaded_prefix.saturating_add(end), total_bytes_all);
                }

                let file_id_str = value_opt_to_string(res_data.file_id.as_ref());
                let photo_id_str = value_opt_to_string(res_data.photo_id.as_ref());

                if use_photo_endpoint {
                    if let Some(pid) = photo_id_str
                        && pid != "-1"
                    {
                        let normal_url = res_data
                            .normal_url
                            .filter(|s| !s.is_empty())
                            .or_else(|| res_data.ori_url.filter(|s| !s.is_empty()))
                            .unwrap_or_default();
                        let hd_url = res_data
                            .hd_url
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| normal_url.clone());
                        let thumb_url = res_data
                            .thumb_url
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| normal_url.clone());
                        final_item = Some(UploadAttachmentResult::Image(UploadedImage {
                            normal_url,
                            hd_url,
                            thumb_url,
                            photo_id: pid,
                            client_file_id: res_data.client_file_id,
                            chunk_id: res_data.chunk_id,
                            width,
                            height,
                            total_size,
                            hd_size: total_size,
                        }));
                    }
                } else if let Some(fid) = file_id_str
                    && fid != "-1"
                {
                    let done = if let Some(direct_url) = res_data
                        .url
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        UploadDoneData {
                            file_id: fid,
                            file_url: direct_url.to_string(),
                        }
                    } else {
                        self.wait_upload_done_with_cancel_or_replay(
                            &fid,
                            total_size,
                            cancel.as_ref(),
                            || async {
                                self.replay_last_upload_chunk(
                                    &upload_url,
                                    type_param,
                                    &encrypted,
                                    &file_name,
                                    &slice,
                                    &fid,
                                )
                                .await
                            },
                        )
                        .await?
                    };
                    let checksum = md5_hasher
                        .as_ref()
                        .map(|h| hex::encode(h.clone().finalize()))
                        .unwrap_or_default();
                    let uploaded_file = UploadedFile {
                        is_video,
                        file_url: done.file_url,
                        file_id: done.file_id,
                        client_file_id: res_data.client_file_id,
                        chunk_id: res_data.chunk_id,
                        checksum,
                        total_size,
                        file_name: file_name.clone(),
                    };
                    final_item = Some(if is_video {
                        UploadAttachmentResult::Video(uploaded_file)
                    } else {
                        UploadAttachmentResult::Others(uploaded_file)
                    });
                }

                let _ = res_data.finished;
            }

            uploaded_prefix = uploaded_prefix.saturating_add(total_size);
            let item = final_item.ok_or_else(|| {
                ZaloError::api(
                    None,
                    format!("Upload finished all {total_chunks} chunk(s) for {file_name} without final ID"),
                )
            })?;
            results.push(item);
        }

        Ok(results)
    }

    /// Sends a previously uploaded image to a thread (`photo_original/send`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_image(
        &self,
        uploaded: &UploadedImage,
        desc: &str,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        mentions: Option<&[OutgoingMention]>,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
    ) -> Result<UploadedAttachmentResult> {
        self.send_uploaded_image_inner(
            uploaded,
            desc,
            thread_id,
            thread_type,
            ttl,
            mentions,
            urgency,
            client_id,
            None,
            None,
            &[],
        )
        .await
    }

    /// Sends a previously uploaded image to a thread while quoting `quote` (`photo_original/send`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_image_with_quote(
        &self,
        uploaded: &UploadedImage,
        desc: &str,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        mentions: Option<&[OutgoingMention]>,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
        quote: Option<&QuoteInput>,
    ) -> Result<UploadedAttachmentResult> {
        self.send_uploaded_image_inner(
            uploaded,
            desc,
            thread_id,
            thread_type,
            ttl,
            mentions,
            urgency,
            client_id,
            None,
            quote,
            &[],
        )
        .await
    }

    /// Sends a previously uploaded image to a thread with optional quote and caption styles (`photo_original/send`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_image_with_quote_and_styles(
        &self,
        uploaded: &UploadedImage,
        desc: &str,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        mentions: Option<&[OutgoingMention]>,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
        quote: Option<&QuoteInput>,
        styles: &[OutgoingStyle],
    ) -> Result<UploadedAttachmentResult> {
        self.send_uploaded_image_inner(
            uploaded,
            desc,
            thread_id,
            thread_type,
            ttl,
            mentions,
            urgency,
            client_id,
            None,
            quote,
            styles,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_uploaded_image_inner(
        &self,
        uploaded: &UploadedImage,
        desc: &str,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        mentions: Option<&[OutgoingMention]>,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
        group_layout: Option<(&str, usize, usize)>,
        quote: Option<&QuoteInput>,
        styles: &[OutgoingStyle],
    ) -> Result<UploadedAttachmentResult> {
        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let is_group = thread_type == ThreadType::Group;
        let scope = if is_group { "group" } else { "message" };
        let url_str = format!("{file_base}/api/{scope}/photo_original/send");
        let cid = client_id.unwrap_or_else(|| Utc::now().timestamp_millis());

        let mut params = serde_json::Map::new();
        params.insert("photoId".into(), serde_json::json!(uploaded.photo_id));
        params.insert("clientId".into(), serde_json::json!(cid.to_string()));
        params.insert("desc".into(), serde_json::json!(desc));
        params.insert("width".into(), serde_json::json!(uploaded.width));
        params.insert("height".into(), serde_json::json!(uploaded.height));
        params.insert("rawUrl".into(), serde_json::json!(uploaded.normal_url));
        params.insert("hdUrl".into(), serde_json::json!(uploaded.hd_url));
        params.insert("thumbUrl".into(), serde_json::json!(uploaded.thumb_url));
        if is_group {
            params.insert("grid".into(), serde_json::json!(thread_id));
            params.insert("oriUrl".into(), serde_json::json!(uploaded.normal_url));
        } else {
            params.insert("toid".into(), serde_json::json!(thread_id));
            params.insert("normalUrl".into(), serde_json::json!(uploaded.normal_url));
        }
        params.insert(
            "hdSize".into(),
            serde_json::json!(uploaded.total_size.to_string()),
        );
        params.insert("zsource".into(), serde_json::json!(-1));
        params.insert("ttl".into(), serde_json::json!(ttl));
        params.insert("imei".into(), serde_json::json!(self.imei()));
        params.insert("jcp".into(), serde_json::json!("{\"convertible\":\"jxl\"}"));

        let mut layout_id_num = None;
        let mut total_items_opt = None;
        if let Some((layout_id, idx_in_group, total_items)) = group_layout {
            layout_id_num = layout_id.parse::<i64>().ok();
            total_items_opt = Some(total_items);
            params.insert("groupLayoutId".into(), serde_json::json!(layout_id));
            params.insert("isGroupLayout".into(), serde_json::json!(1));
            params.insert("idInGroup".into(), serde_json::json!(idx_in_group));
            params.insert("totalItemInGroup".into(), serde_json::json!(total_items));
            params.insert(
                "extMsgProp".into(),
                serde_json::json!(format!("{{\"groupMediaMsg\":{{\"groupLayoutId\":\"{layout_id}\"}}}}")),
            );
        }

        if is_group && let Some(m) = mentions {
            let built = build_mentions_json(thread_type, desc, m)?;
            if !built.is_empty() {
                params.insert(
                    "mentionInfo".into(),
                    serde_json::json!(serde_json::to_string(&built)?),
                );
            }
        }

        if !desc.is_empty() {
            apply_text_properties(&mut params, styles);
        }

        if let Some(q) = quote {
            apply_quote(&mut params, q, is_group)?;
        }

        apply_urgency(&mut params, urgency);

        let res: SendMessageResult = self
            .post_encrypted_json(
                &url_str,
                &serde_json::Value::Object(params),
                &[("nretry", "0")],
            )
            .await?;

        Ok(UploadedAttachmentResult {
            client_id: cid,
            msg_id: res.msg_id.to_string(),
            href: uploaded.normal_url.clone(),
            thumb: uploaded.thumb_url.clone(),
            hd_url: uploaded.hd_url.clone(),
            file_size: uploaded.total_size as i64,
            width: (uploaded.width > 0).then_some(uploaded.width),
            height: (uploaded.height > 0).then_some(uploaded.height),
            file_name: String::new(),
            is_image: true,
            group_layout_id: layout_id_num,
            total_item_in_group: total_items_opt,
        })
    }

    /// Sends a borderless photo-sticker image by CDN URL (`/api/message/photo_url` or `/api/group/photo_url`).
    pub async fn send_photo_by_url(
        &self,
        opts: &PhotoStickerSendOptions,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<SendMessageResult> {
        let cid = opts
            .client_id
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let params =
            build_send_photo_by_url_params(opts, thread_id, thread_type, cid, self.imei())?;
        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let scope = if thread_type == ThreadType::Group {
            "group"
        } else {
            "message"
        };
        let url_str = format!("{file_base}/api/{scope}/photo_url");
        self.post_encrypted_json(&url_str, &params, &[("nretry", "0")])
            .await
    }

    /// Sends a previously uploaded video or general file (`asyncfile/msg`).
    pub async fn send_uploaded_file(
        &self,
        uploaded: &UploadedFile,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
    ) -> Result<UploadedAttachmentResult> {
        self.send_uploaded_file_with_quote(
            uploaded,
            thread_id,
            thread_type,
            ttl,
            urgency,
            client_id,
            None,
        )
        .await
    }

    /// Sends a previously uploaded video or general file with an optional quoted reply (`asyncfile/msg`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_file_with_quote(
        &self,
        uploaded: &UploadedFile,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
        quote: Option<&QuoteInput>,
    ) -> Result<UploadedAttachmentResult> {
        let cid = client_id.unwrap_or(uploaded.client_file_id);
        let params = build_send_uploaded_file_params_with_quote(
            uploaded,
            thread_id,
            thread_type,
            ttl,
            urgency,
            cid,
            self.imei(),
            quote,
        )?;
        self.dispatch_uploaded_file_params(
            uploaded,
            &uploaded.file_name,
            thread_type,
            cid,
            &params,
        )
        .await
    }

    /// Sends a previously uploaded zipped folder (`asyncfile/msg` with `fType = 2`, `fileCount`, and `fdata`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_folder_zip(
        &self,
        uploaded: &UploadedFile,
        file_count: u32,
        fdata: Option<&serde_json::Value>,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
    ) -> Result<UploadedAttachmentResult> {
        let clean_tid = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if uploaded.file_id.trim().is_empty() || clean_tid.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "send_uploaded_folder_zip requires non-empty file_id and thread_id".into(),
            ));
        }
        let cid = client_id.unwrap_or(uploaded.client_file_id);
        let normalized_name = normalize_folder_zip_name(&uploaded.file_name);
        let fdata_json = match fdata {
            Some(v) => serde_json::to_string(v)?,
            None => "{}".to_string(),
        };
        let params = build_send_uploaded_attachment_params(
            uploaded,
            clean_tid,
            thread_type,
            ttl,
            urgency,
            cid,
            self.imei(),
            None,
            2,
            file_count,
            &fdata_json,
            &normalized_name,
        )?;
        self.dispatch_uploaded_file_params(uploaded, &normalized_name, thread_type, cid, &params)
            .await
    }

    async fn dispatch_uploaded_file_params(
        &self,
        uploaded: &UploadedFile,
        effective_file_name: &str,
        thread_type: ThreadType,
        cid: i64,
        params: &serde_json::Value,
    ) -> Result<UploadedAttachmentResult> {
        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let scope = if thread_type == ThreadType::Group {
            "group"
        } else {
            "message"
        };
        let url_str = format!("{file_base}/api/{scope}/asyncfile/msg");
        let res: SendMessageResult = self
            .post_encrypted_json(&url_str, params, &[("nretry", "0")])
            .await?;

        Ok(UploadedAttachmentResult {
            client_id: cid,
            msg_id: res.msg_id.to_string(),
            href: uploaded.file_url.clone(),
            thumb: String::new(),
            hd_url: String::new(),
            file_size: uploaded.total_size as i64,
            width: None,
            height: None,
            file_name: effective_file_name.to_string(),
            is_image: false,
            group_layout_id: None,
            total_item_in_group: None,
        })
    }

    /// Uploads a thumbnail + GIF and sends it to a user or group thread.
    pub async fn send_gif(
        &self,
        gif: &AttachmentInput,
        msg: &str,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        urgency: Option<Urgency>,
    ) -> Result<SendMessageResult> {
        let sent = self
            .send_gif_with_thumb(gif, None, msg, thread_id, thread_type, ttl, urgency, None)
            .await?;
        Ok(SendMessageResult {
            msg_id: sent.msg_id.parse().unwrap_or(0),
        })
    }

    /// Uploads a GIF with an explicit PNG thumbnail (or valid synthesized PNG fallback) in chunks.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_gif_with_thumb(
        &self,
        gif: &AttachmentInput,
        thumb_png_bytes: Option<&[u8]>,
        msg: &str,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
    ) -> Result<UploadedAttachmentResult> {
        self.send_gif_with_thumb_inner(
            gif,
            thumb_png_bytes,
            msg,
            thread_id,
            thread_type,
            ttl,
            urgency,
            client_id,
            None,
            None,
            None,
        )
        .await
    }

    /// Uploads a GIF and sends it with an optional quoted reply.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_gif_with_quote(
        &self,
        gif: &AttachmentInput,
        thumb_png_bytes: Option<&[u8]>,
        msg: &str,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
        quote: Option<&QuoteInput>,
    ) -> Result<UploadedAttachmentResult> {
        self.send_gif_with_thumb_inner(
            gif,
            thumb_png_bytes,
            msg,
            thread_id,
            thread_type,
            ttl,
            urgency,
            client_id,
            None,
            None,
            quote,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_gif_with_thumb_inner(
        &self,
        gif: &AttachmentInput,
        thumb_png_bytes: Option<&[u8]>,
        msg: &str,
        thread_id: &str,
        thread_type: ThreadType,
        ttl: u64,
        urgency: Option<Urgency>,
        client_id: Option<i64>,
        progress: Option<UploadProgressCallback>,
        cancel: Option<UploadCancelFlag>,
        quote: Option<&QuoteInput>,
    ) -> Result<UploadedAttachmentResult> {
        check_upload_cancelled(cancel.as_ref())?;
        let sharefile = &self.server_info().settings.features.sharefile;
        let gif_limit_mb = if sharefile.max_size_gif > 0 {
            sharefile.max_size_gif
        } else {
            sharefile.max_size_share_file_v3
        };
        let gif_max_mb = (gif_limit_mb > 0).then_some((gif_limit_mb, "GIF"));
        let (file_name, bytes, opt_w, opt_h) = read_attachment_bytes(gif, gif_max_mb).await?;
        if bytes.is_empty() {
            return Err(ZaloError::InvalidArgument(format!(
                "Cannot upload empty GIF: {file_name}"
            )));
        }
        let total_size = bytes.len() as u64;

        let (width, height) = match (opt_w, opt_h) {
            (Some(w), Some(h)) => (w, h),
            _ => detect_image_dimensions(&bytes).unwrap_or((0, 0)),
        };

        let thumb_bytes = match thumb_png_bytes {
            Some(explicit) if !explicit.is_empty() => explicit.to_vec(),
            _ if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => bytes.clone(),
            _ => build_minimal_png()?,
        };

        let cid = client_id.unwrap_or_else(|| Utc::now().timestamp_millis());
        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let upthumb_url_base = format!("{file_base}/api/message/upthumb");
        let is_group = thread_type == ThreadType::Group;
        let mut upthumb_params = serde_json::Map::new();
        upthumb_params.insert("clientId".into(), serde_json::json!(cid));
        upthumb_params.insert("imei".into(), serde_json::json!(self.imei()));
        if is_group {
            upthumb_params.insert("isGroup".into(), serde_json::json!(1));
        }
        let enc_upthumb = crypto::encode_aes(
            self.secret_key(),
            &serde_json::Value::Object(upthumb_params).to_string(),
        )?;
        let upthumb_url = self
            .http
            .make_url(&upthumb_url_base, &[("params", &enc_upthumb)], true)?;

        let thumb_part = Part::bytes(thumb_bytes)
            .file_name("blob.png")
            .mime_str("image/png")
            .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
        let thumb_form = Form::new().part("fileContent", thumb_part);
        let thumb_resp = self.http.post_multipart(upthumb_url, thumb_form, None).await?;

        #[derive(Debug, Default, Deserialize)]
        struct UpthumbResp {
            #[serde(default, deserialize_with = "de_string_from_any")]
            url: String,
            #[serde(rename = "oriUrl", default, deserialize_with = "de_string_from_any")]
            ori_url: String,
            #[serde(rename = "hdUrl", default, deserialize_with = "de_string_from_any")]
            hd_url: String,
            #[serde(rename = "normalUrl", default, deserialize_with = "de_string_from_any")]
            normal_url: String,
            #[serde(rename = "thumbUrl", default, deserialize_with = "de_string_from_any")]
            thumb_url: String,
        }
        let thumb_val = self
            .http
            .resolve_zalo_value(thumb_resp, Some(self.secret_key()))
            .await?;
        let thumb_data: UpthumbResp = if thumb_val.is_null() {
            UpthumbResp::default()
        } else {
            serde_json::from_value(thumb_val)?
        };
        let thumb_url_str = [
            thumb_data.url,
            thumb_data.ori_url,
            thumb_data.hd_url,
            thumb_data.normal_url,
            thumb_data.thumb_url,
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();

        let scope = if is_group { "group" } else { "message" };
        let clean_tid = if is_group {
            thread_id.strip_prefix('g').unwrap_or(thread_id)
        } else {
            thread_id
        };
        let gif_url_base = format!("{file_base}/api/{scope}/gif");
        let chunk_size = if sharefile.chunk_size_file > 0 {
            sharefile.chunk_size_file as usize
        } else {
            512 * 1024
        };
        let total_chunks = bytes.len().div_ceil(chunk_size);
        let checksum = crypto::md5_hex(&bytes);
        let mut final_msg_id = 0i64;

        for chunk_idx in 0..total_chunks {
            check_upload_cancelled(cancel.as_ref())?;
            let start = chunk_idx * chunk_size;
            let end = ((chunk_idx + 1) * chunk_size).min(bytes.len());
            let slice = bytes[start..end].to_vec();

            let mut params = serde_json::Map::new();
            params.insert("clientId".into(), serde_json::json!(cid.to_string()));
            params.insert("fileName".into(), serde_json::json!(file_name));
            params.insert("totalSize".into(), serde_json::json!(total_size));
            params.insert("width".into(), serde_json::json!(width));
            params.insert("height".into(), serde_json::json!(height));
            params.insert("msg".into(), serde_json::json!(msg));
            params.insert("type".into(), serde_json::json!(1));
            params.insert("ttl".into(), serde_json::json!(ttl));
            if is_group {
                params.insert("visibility".into(), serde_json::json!(0));
                params.insert("grid".into(), serde_json::json!(clean_tid));
            } else {
                params.insert("toid".into(), serde_json::json!(clean_tid));
            }
            params.insert("thumb".into(), serde_json::json!(thumb_url_str));
            params.insert("checksum".into(), serde_json::json!(checksum));
            params.insert("totalChunk".into(), serde_json::json!(total_chunks));
            params.insert("chunkId".into(), serde_json::json!(chunk_idx + 1));
            if let Some(q) = quote {
                apply_quote(&mut params, q, is_group)?;
            }
            apply_urgency(&mut params, urgency);

            let enc_gif = crypto::encode_aes(
                self.secret_key(),
                &serde_json::Value::Object(params).to_string(),
            )?;
            let gif_val = post_chunk_with_retry(cancel.as_ref(), || async {
                let gif_url = self.http.make_url(
                    &gif_url_base,
                    &[("nretry", "0"), ("params", &enc_gif), ("type", "1")],
                    true,
                )?;
                let gif_part = Part::bytes(slice.clone())
                    .file_name(file_name.clone())
                    .mime_str("application/octet-stream")
                    .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
                let gif_form = Form::new().part("chunkContent", gif_part);
                let gif_resp = self.http.post_multipart(gif_url, gif_form, None).await?;
                self.http
                    .resolve_zalo_value(gif_resp, Some(self.secret_key()))
                    .await
            })
            .await?;
            if let Some(ref cb) = progress {
                cb(end as u64, total_size);
            }
            if !gif_val.is_null()
                && let Ok(parsed) = serde_json::from_value::<SendMessageResult>(gif_val)
                && parsed.msg_id > 0
            {
                final_msg_id = parsed.msg_id;
            }
        }

        Ok(UploadedAttachmentResult {
            client_id: cid,
            msg_id: final_msg_id.to_string(),
            href: String::new(),
            thumb: thumb_url_str,
            hd_url: String::new(),
            file_size: total_size as i64,
            width: (width > 0).then_some(width),
            height: (height > 0).then_some(height),
            file_name,
            is_image: true,
            group_layout_id: None,
            total_item_in_group: None,
        })
    }

    /// Sends an MP3/AAC voice message directly (`/api/message/voicemp3` or `/api/group/sendmp3`).
    pub async fn send_voice_mp3(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        audio_bytes: &[u8],
        filename: &str,
        mime_type: &str,
        client_id: i64,
    ) -> Result<SendMessageResponse> {
        if thread_id.trim().is_empty() || audio_bytes.is_empty() || filename.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id, audio_bytes, or filename for send_voice_mp3".into(),
            ));
        }
        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let is_group = thread_type == ThreadType::Group;
        let client_id_str = client_id.to_string();
        let (endpoint, type_param, params) = if is_group {
            let clean_gid = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
            (
                format!("{file_base}/api/group/sendmp3"),
                "11",
                serde_json::json!({ "grid": clean_gid, "clientId": client_id_str }),
            )
        } else {
            (
                format!("{file_base}/api/message/voicemp3"),
                "2",
                serde_json::json!({ "toid": thread_id.trim(), "clientId": client_id_str }),
            )
        };
        let enc = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let url = self
            .http
            .make_url(&endpoint, &[("type", type_param), ("params", &enc)], true)?;
        let resolved_mime = if mime_type.trim().is_empty() {
            "audio/mpeg"
        } else {
            mime_type.trim()
        };
        let part = Part::bytes(audio_bytes.to_vec())
            .file_name(filename.to_string())
            .mime_str(resolved_mime)
            .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
        let form = Form::new().part("fileContent", part);
        let resp = self.http.post_multipart(url, form, None).await?;
        let val = self
            .http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await?;

        let msg_result = if val.is_null() {
            SendMessageResult::default()
        } else {
            serde_json::from_value::<SendMessageResult>(val).unwrap_or_default()
        };
        Ok(SendMessageResponse {
            message: Some(msg_result),
            attachment: Vec::new(),
        })
    }

    /// Chunk-uploads voice audio (`/api/{message,group}/voice/upload`) and sends via forward (`msgType = 3`).
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_and_send_voice(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        audio_bytes: &[u8],
        filename: &str,
        client_id: i64,
        ttl: Option<i64>,
        duration_ms: Option<i64>,
    ) -> Result<UploadedVoiceResult> {
        if thread_id.trim().is_empty() || audio_bytes.is_empty() || filename.trim().is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id, audio_bytes, or filename for upload_and_send_voice".into(),
            ));
        }
        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let is_group = thread_type == ThreadType::Group;
        let clean_tid = if is_group {
            thread_id.strip_prefix('g').unwrap_or(thread_id).trim()
        } else {
            thread_id.trim()
        };
        let type_param = if is_group { "11" } else { "2" };
        let upload_url = format!(
            "{file_base}/api/{}/voice/upload",
            if is_group { "group" } else { "message" }
        );
        let voice_file_type = detect_voice_file_type(filename, audio_bytes);
        let (voice_url, _) = self
            .upload_chunks_for_url(
                &upload_url,
                type_param,
                clean_tid,
                is_group,
                filename,
                ChunkUploadSource::Bytes(audio_bytes),
                client_id,
                true,
                Some(voice_file_type),
                None,
                None,
            )
            .await?;

        let fw = ForwardMessageInput::custom(
            forward_msg_type::VOICE,
            build_voice_forward_msg_info(&voice_url, duration_ms),
            ttl.map(|v| v.max(0) as u64),
            None,
            Some(client_id),
        );
        let fw_res = self
            .forward_message(&fw, &[clean_tid], thread_type)
            .await?;
        let msg_id = fw_res
            .success
            .first()
            .map(|s| s.msg_id.clone())
            .unwrap_or_default();
        Ok(UploadedVoiceResult {
            msg_id,
            client_id,
            voice_url,
        })
    }

    /// Uploads thumbnail + video chunks and delivers a native `chat.video.msg` (`msgType = 5`).
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_and_send_video(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        video_path: &Path,
        thumb_jpeg_bytes: &[u8],
        width: u32,
        height: u32,
        duration_ms: i64,
        title: &str,
        client_id: i64,
        ttl: Option<i64>,
        urgency: Option<Urgency>,
    ) -> Result<UploadedVideoResult> {
        self.upload_and_send_video_with_progress(
            thread_id,
            thread_type,
            video_path,
            thumb_jpeg_bytes,
            width,
            height,
            duration_ms,
            title,
            client_id,
            ttl,
            urgency,
            None,
        )
        .await
    }

    /// Uploads thumbnail + video chunks with byte-level chunk progress and delivers `chat.video.msg` (`msgType = 5`).
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_and_send_video_with_progress(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        video_path: &Path,
        thumb_jpeg_bytes: &[u8],
        width: u32,
        height: u32,
        duration_ms: i64,
        title: &str,
        client_id: i64,
        ttl: Option<i64>,
        urgency: Option<Urgency>,
        progress: Option<UploadProgressCallback>,
    ) -> Result<UploadedVideoResult> {
        self.upload_and_send_video_with_progress_cancel_and_quote(
            thread_id,
            thread_type,
            video_path,
            thumb_jpeg_bytes,
            width,
            height,
            duration_ms,
            title,
            client_id,
            ttl,
            urgency,
            progress,
            None,
            None,
        )
        .await
    }

    /// Uploads thumbnail + video chunks with progress and cancellation support (`chat.video.msg`).
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_and_send_video_with_progress_cancel(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        video_path: &Path,
        thumb_jpeg_bytes: &[u8],
        width: u32,
        height: u32,
        duration_ms: i64,
        title: &str,
        client_id: i64,
        ttl: Option<i64>,
        urgency: Option<Urgency>,
        progress: Option<UploadProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> Result<UploadedVideoResult> {
        self.upload_and_send_video_with_progress_cancel_and_quote(
            thread_id,
            thread_type,
            video_path,
            thumb_jpeg_bytes,
            width,
            height,
            duration_ms,
            title,
            client_id,
            ttl,
            urgency,
            progress,
            cancel,
            None,
        )
        .await
    }

    /// Uploads thumbnail + video chunks with progress, cancellation, and an optional quoted reply.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_and_send_video_with_progress_cancel_and_quote(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        video_path: &Path,
        thumb_jpeg_bytes: &[u8],
        width: u32,
        height: u32,
        duration_ms: i64,
        title: &str,
        client_id: i64,
        ttl: Option<i64>,
        urgency: Option<Urgency>,
        progress: Option<UploadProgressCallback>,
        cancel: Option<UploadCancelFlag>,
        quote: Option<&QuoteInput>,
    ) -> Result<UploadedVideoResult> {
        if thread_id.trim().is_empty() || thumb_jpeg_bytes.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id or thumb_jpeg_bytes for upload_and_send_video".into(),
            ));
        }
        check_upload_cancelled(cancel.as_ref())?;
        let video_name = video_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("video.mp4")
            .to_string();
        let video_file = tokio::fs::File::open(video_path).await?;
        let meta_len = video_file.metadata().await?.len();
        if meta_len == 0 {
            return Err(ZaloError::InvalidArgument(format!(
                "Cannot upload empty video: {}",
                video_path.display()
            )));
        }
        let sharefile = &self.server_info().settings.features.sharefile;
        if sharefile.max_size_share_file_v3 > 0 {
            let limit = (sharefile.max_size_share_file_v3 as u64).saturating_mul(1024 * 1024);
            if meta_len > limit {
                return Err(ZaloError::InvalidArgument(format!(
                    "File {video_name} exceeds maximum size of {} MB",
                    sharefile.max_size_share_file_v3
                )));
            }
        }

        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let is_group = thread_type == ThreadType::Group;
        let scope = if is_group { "group" } else { "message" };
        let type_param = if is_group { "11" } else { "2" };
        let clean_tid = if is_group {
            thread_id.strip_prefix('g').unwrap_or(thread_id).trim()
        } else {
            thread_id.trim()
        };

        let thumb_upload_url = format!("{file_base}/api/{scope}/video/thumb/upload");
        let (thumb_url, _) = self
            .upload_chunks_for_url(
                &thumb_upload_url,
                type_param,
                clean_tid,
                is_group,
                "thumb.jpg",
                ChunkUploadSource::Bytes(thumb_jpeg_bytes),
                client_id,
                false,
                None,
                None,
                cancel.as_ref(),
            )
            .await?;

        let video_upload_url = format!("{file_base}/api/{scope}/video/file/upload");
        let (video_url, _) = self
            .upload_chunks_for_url(
                &video_upload_url,
                type_param,
                clean_tid,
                is_group,
                &video_name,
                ChunkUploadSource::File {
                    file: video_file,
                    total_size: meta_len,
                },
                client_id + 1,
                true,
                None,
                progress.as_ref(),
                cancel.as_ref(),
            )
            .await?;

        check_upload_cancelled(cancel.as_ref())?;
        let file_size = meta_len;
        let forwarded_client_id = client_id + 2;
        let fw = ForwardMessageInput::custom(
            forward_msg_type::VIDEO,
            serde_json::json!({
                "videoUrl": video_url,
                "thumbUrl": thumb_url,
                "duration": duration_ms,
                "width": width,
                "height": height,
                "fileSize": file_size,
                "title": title,
            }),
            ttl.map(|v| v.max(0) as u64),
            None,
            Some(forwarded_client_id),
        )
        .with_urgency(urgency);
        let fw_res = self
            .forward_message_inner(&fw, &[clean_tid], thread_type, quote)
            .await?;
        let msg_id = fw_res
            .success
            .first()
            .map(|s| s.msg_id.clone())
            .unwrap_or_default();

        Ok(UploadedVideoResult {
            msg_id,
            client_id: forwarded_client_id,
            video_url,
            thumb_url,
            file_size,
            width,
            height,
            duration_ms,
            title: title.to_string(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_chunks_for_url(
        &self,
        upload_url: &str,
        type_param: &str,
        clean_tid: &str,
        is_group: bool,
        file_name: &str,
        mut source: ChunkUploadSource<'_>,
        client_id: i64,
        wait_ws_done: bool,
        file_type: Option<&str>,
        progress: Option<&UploadProgressCallback>,
        cancel: Option<&UploadCancelFlag>,
    ) -> Result<(String, Option<String>)> {
        let sharefile = &self.server_info().settings.features.sharefile;
        let chunk_size = if sharefile.chunk_size_file > 0 {
            sharefile.chunk_size_file as usize
        } else {
            512 * 1024
        };
        let total_size = match &source {
            ChunkUploadSource::Bytes(bytes) => bytes.len() as u64,
            ChunkUploadSource::File { total_size, .. } => *total_size,
        };
        if total_size == 0 {
            return Err(ZaloError::InvalidArgument(format!(
                "Cannot upload empty file: {file_name}"
            )));
        }
        let total_chunks = total_size.div_ceil(chunk_size as u64) as usize;

        for chunk_idx in 0..total_chunks {
            check_upload_cancelled(cancel)?;
            let start = (chunk_idx as u64).saturating_mul(chunk_size as u64);
            let end = ((chunk_idx as u64).saturating_add(1).saturating_mul(chunk_size as u64))
                .min(total_size);
            let expected_len = (end - start) as usize;
            let slice = match &mut source {
                ChunkUploadSource::Bytes(bytes) => bytes[start as usize..end as usize].to_vec(),
                ChunkUploadSource::File { file, .. } => {
                    let buf = read_file_chunk(file, expected_len).await?;
                    if buf.len() != expected_len {
                        return Err(ZaloError::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            format!("Unexpected EOF while reading {file_name}"),
                        )));
                    }
                    buf
                }
            };

            let params = build_upload_chunk_params(
                clean_tid,
                is_group,
                total_chunks,
                chunk_idx + 1,
                file_name,
                client_id,
                total_size,
                self.imei(),
                file_type,
            );

            let enc = crypto::encode_aes(self.secret_key(), &params.to_string())?;
            let val = post_chunk_with_retry(cancel, || async {
                let url = self.http.make_url(
                    upload_url,
                    &[("type", type_param), ("params", &enc)],
                    true,
                )?;
                let part = Part::bytes(slice.clone())
                    .file_name(file_name.to_string())
                    .mime_str("application/octet-stream")
                    .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
                let form = Form::new().part("chunkContent", part);
                let resp = self.http.post_multipart(url, form, None).await?;
                self.http
                    .resolve_zalo_value(resp, Some(self.secret_key()))
                    .await
            })
            .await?;
            if let Some(cb) = progress {
                cb(end, total_size);
            }

            if let Some(direct_url) = extract_uploaded_url(&val) {
                let id_opt = value_opt_to_string(
                    val.get("fileId").or_else(|| val.get("photoId")),
                );
                return Ok((direct_url, id_opt));
            }

            if wait_ws_done
                && let Some(fid) = value_opt_to_string(val.get("fileId"))
                && fid != "-1"
            {
                let done = self.wait_upload_done_with_cancel(&fid, cancel).await?;
                return Ok((done.file_url, Some(done.file_id)));
            }
        }

        Err(ZaloError::api(
            None,
            format!("Upload {file_name} completed all chunks without URL or fileId"),
        ))
    }

    /// Adds or removes a reaction on a message.
    pub async fn add_reaction(
        &self,
        reaction: &ReactionKind,
        dest: &ReactionTarget,
    ) -> Result<AddReactionResponse> {
        let entry = ReactionBatchEntry::new(&dest.msg_id, &dest.cli_msg_id, reaction.clone());
        let val = self
            .add_reactions_batch(&dest.thread_id, dest.thread_type, &[entry])
            .await?;

        let msg_ids = match val.get("msgIds") {
            Some(serde_json::Value::String(s)) => serde_json::from_str::<Vec<i64>>(s)?,
            Some(serde_json::Value::Array(arr)) => arr.iter().filter_map(|v| v.as_i64()).collect(),
            _ => Vec::new(),
        };
        Ok(AddReactionResponse { msg_ids })
    }

    /// Sends one or more reactions in a single batched `react_list` request (`/api/{message,group}/reaction`).
    pub async fn add_reactions_batch(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        items: &[ReactionBatchEntry],
    ) -> Result<serde_json::Value> {
        if items.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing reaction items for add_reactions_batch".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().reaction, "reaction")?;
        let url_str = match thread_type {
            ThreadType::User => format!("{base}/api/message/reaction"),
            ThreadType::Group => format!("{base}/api/group/reaction"),
        };
        let params = build_reactions_batch_params(
            thread_id,
            thread_type,
            items,
            self.imei(),
            Utc::now().timestamp_millis(),
        )?;
        self.post_encrypted_value(&url_str, &params, &[]).await
    }

    /// Acknowledges reaction delivery for message IDs (`/api/{message,group}/react_delivered`).
    pub async fn send_react_delivered(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        msg_ids: &[&str],
    ) -> Result<StatusResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().reaction, "reaction")?;
        let url_str = match thread_type {
            ThreadType::User => format!("{base}/api/message/react_delivered"),
            ThreadType::Group => format!("{base}/api/group/react_delivered"),
        };
        let params = build_react_delivered_params(thread_id, thread_type, msg_ids, self.imei())?;
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Marks reactions as seen / clears unread reactions (`/api/{message,group}/react_seen`).
    pub async fn send_react_seen(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        msg_ids: &[&str],
    ) -> Result<StatusResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().reaction, "reaction")?;
        let url_str = match thread_type {
            ThreadType::User => format!("{base}/api/message/react_seen"),
            ThreadType::Group => format!("{base}/api/group/react_seen"),
        };
        let params = build_react_seen_params(thread_id, thread_type, msg_ids, self.imei())?;
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Recalls (undoes) a previously sent message for everyone.
    pub async fn undo_message(
        &self,
        msg_id: &str,
        cli_msg_id: &str,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<StatusResponse> {
        let url_str = match thread_type {
            ThreadType::User => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                format!("{base}/api/message/undo")
            }
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                format!("{base}/api/group/undomsg")
            }
        };

        let mut params = serde_json::Map::new();
        params.insert("msgId".into(), serde_json::json!(msg_id));
        params.insert(
            "clientId".into(),
            serde_json::json!(Utc::now().timestamp_millis()),
        );
        params.insert("cliMsgIdUndo".into(), serde_json::json!(cli_msg_id));

        if thread_type == ThreadType::Group {
            params.insert("grid".into(), serde_json::json!(thread_id));
            params.insert("visibility".into(), serde_json::json!(0));
            params.insert("imei".into(), serde_json::json!(self.imei()));
        } else {
            params.insert("toid".into(), serde_json::json!(thread_id));
        }

        let val = self
            .post_encrypted_value(&url_str, &serde_json::Value::Object(params), &[])
            .await?;
        parse_status_response(val)
    }

    /// Recalls multiple messages in a single batch (`/api/message/multi_undo` or `/api/group/multi_undomsg`).
    pub async fn undo_messages_batch(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        targets: &[UndoTarget],
    ) -> Result<StatusResponse> {
        if thread_id.trim().is_empty() || targets.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id or targets for undo_messages_batch".into(),
            ));
        }
        let (url_str, params) = match thread_type {
            ThreadType::User => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                (
                    format!("{base}/api/message/multi_undo"),
                    serde_json::json!({
                        "toid": thread_id.trim(),
                        "msgs": targets,
                    }),
                )
            }
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                let clean_gid = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
                (
                    format!("{base}/api/group/multi_undomsg"),
                    serde_json::json!({
                        "grid": clean_gid,
                        "msgs": targets,
                    }),
                )
            }
        };
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Deletes a message locally (`only_me = true`) or for everyone in a group (`only_me = false`).
    pub async fn delete_message(
        &self,
        target: &DeleteMessageTarget,
        only_me: bool,
    ) -> Result<StatusResponse> {
        self.delete_messages_batch(
            &target.thread_id,
            target.thread_type,
            std::slice::from_ref(target),
            only_me,
        )
        .await
    }

    /// Deletes multiple messages in a single batch (`/api/message/delete` or `/api/group/deletemsg`).
    pub async fn delete_messages_batch(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        targets: &[DeleteMessageTarget],
        only_me: bool,
    ) -> Result<StatusResponse> {
        if thread_id.trim().is_empty() || targets.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id or targets for delete_messages_batch".into(),
            ));
        }
        let is_group = thread_type == ThreadType::Group;
        if !is_group && !only_me {
            return Err(ZaloError::InvalidArgument(
                "Cannot delete message for everyone in a private chat".into(),
            ));
        }
        if !only_me && targets.iter().any(|t| t.uid_from == self.uid()) {
            return Err(ZaloError::InvalidArgument(
                "To delete your own message for everyone, use undo_message instead".into(),
            ));
        }

        let clean_tid = if is_group {
            thread_id.strip_prefix('g').unwrap_or(thread_id).trim()
        } else {
            thread_id.trim()
        };
        let url_str = match thread_type {
            ThreadType::User => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                format!("{base}/api/message/delete")
            }
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                format!("{base}/api/group/deletemsg")
            }
        };

        let msgs: Vec<serde_json::Value> = targets
            .iter()
            .map(|target| {
                let dest_id = if target.thread_id.is_empty() {
                    clean_tid
                } else {
                    target.thread_id.strip_prefix('g').unwrap_or(&target.thread_id)
                };
                serde_json::json!({
                    "cliMsgId": target.cli_msg_id,
                    "globalMsgId": target.msg_id,
                    "ownerId": target.uid_from,
                    "destId": dest_id,
                })
            })
            .collect();

        let mut params = serde_json::Map::new();
        params.insert(
            if is_group { "grid" } else { "toid" }.into(),
            serde_json::json!(clean_tid),
        );
        params.insert(
            "cliMsgId".into(),
            serde_json::json!(Utc::now().timestamp_millis()),
        );
        params.insert("msgs".into(), serde_json::Value::Array(msgs));
        params.insert("onlyMe".into(), serde_json::json!(if only_me { 1 } else { 0 }));
        if !is_group {
            params.insert("imei".into(), serde_json::json!(self.imei()));
        }

        let val = self
            .post_encrypted_value(&url_str, &serde_json::Value::Object(params), &[])
            .await?;
        parse_status_response(val)
    }

    async fn wait_upload_done_with_cancel(
        &self,
        fid: &str,
        cancel: Option<&UploadCancelFlag>,
    ) -> Result<UploadDoneData> {
        check_upload_cancelled(cancel)?;
        let mut waiter = self.register_upload_waiter(fid.to_string());
        let Some(flag) = cancel else {
            return match tokio::time::timeout(UPLOAD_WS_TIMEOUT, waiter).await {
                Ok(Ok(done)) => Ok(done),
                Ok(Err(_)) => {
                    self.remove_upload_waiter(fid);
                    Err(ZaloError::WebSocket(format!(
                        "Upload completion channel dropped for fileId {fid}"
                    )))
                }
                Err(_) => {
                    self.remove_upload_waiter(fid);
                    Err(ZaloError::Timeout(format!(
                        "Timed out waiting for WS file_done for fileId {fid}"
                    )))
                }
            };
        };

        let deadline = tokio::time::Instant::now() + UPLOAD_WS_TIMEOUT;
        loop {
            if flag.load(Ordering::Acquire) {
                self.remove_upload_waiter(fid);
                return Err(ZaloError::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                self.remove_upload_waiter(fid);
                return Err(ZaloError::Timeout(format!(
                    "Timed out waiting for WS file_done for fileId {fid}"
                )));
            }
            let step = remaining.min(UPLOAD_CANCEL_POLL_INTERVAL);
            tokio::select! {
                res = &mut waiter => {
                    return match res {
                        Ok(done) => Ok(done),
                        Err(_) => {
                            self.remove_upload_waiter(fid);
                            Err(ZaloError::WebSocket(format!(
                                "Upload completion channel dropped for fileId {fid}"
                            )))
                        }
                    };
                }
                _ = tokio::time::sleep(step) => {}
            }
        }
    }

    async fn replay_last_upload_chunk(
        &self,
        upload_url: &str,
        type_param: &str,
        encrypted_params: &str,
        file_name: &str,
        slice: &[u8],
        expected_fid: &str,
    ) -> Result<Option<UploadDoneData>> {
        let url = self.http.make_url(
            upload_url,
            &[("type", type_param), ("params", encrypted_params)],
            true,
        )?;
        let part = Part::bytes(slice.to_vec())
            .file_name(file_name.to_string())
            .mime_str("application/octet-stream")
            .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
        let form = Form::new().part("chunkContent", part);
        let resp = self.http.post_multipart(url, form, None).await?;
        let res_data: RawUploadResp = self
            .http
            .resolve_zalo_upload_json(resp, Some(self.secret_key()))
            .await?;
        let resp_fid = value_opt_to_string(res_data.file_id.as_ref())
            .filter(|s| !s.is_empty() && s != "-1");
        if let Some(ref rfid) = resp_fid
            && rfid != expected_fid
        {
            return Ok(None);
        }
        let Some(file_url) = res_data
            .url
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
        else {
            return Ok(None);
        };
        Ok(Some(UploadDoneData {
            file_id: resp_fid.unwrap_or_else(|| expected_fid.to_string()),
            file_url,
        }))
    }

    async fn wait_upload_done_with_cancel_or_replay<F, Fut>(
        &self,
        fid: &str,
        total_size: u64,
        cancel: Option<&UploadCancelFlag>,
        replay_fn: F,
    ) -> Result<UploadDoneData>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<Option<UploadDoneData>>>,
    {
        const SMALL_REPLAY_DELAYS: [Duration; 3] = [
            Duration::from_secs(3),
            Duration::from_secs(8),
            Duration::from_secs(18),
        ];
        const LARGE_REPLAY_SECS: [u64; 6] = [30, 35, 40, 45, 50, 60];
        if total_size <= 2 * 1024 * 1024 {
            self.wait_upload_done_with_replay_schedule(
                fid,
                cancel,
                &SMALL_REPLAY_DELAYS,
                Duration::from_secs(30),
                replay_fn,
            )
            .await
        } else {
            let idx = ((total_size / 31_457_280) as usize).min(LARGE_REPLAY_SECS.len() - 1);
            let bucket = [Duration::from_secs(LARGE_REPLAY_SECS[idx])];
            self.wait_upload_done_with_replay_schedule(
                fid,
                cancel,
                &bucket,
                bucket[0],
                replay_fn,
            )
            .await
        }
    }

    async fn wait_upload_done_with_replay_schedule<F, Fut>(
        &self,
        fid: &str,
        cancel: Option<&UploadCancelFlag>,
        replay_delays: &[Duration],
        repeat_delay: Duration,
        mut replay_fn: F,
    ) -> Result<UploadDoneData>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<Option<UploadDoneData>>>,
    {
        check_upload_cancelled(cancel)?;
        let mut waiter = self.register_upload_waiter(fid.to_string());
        let deadline = tokio::time::Instant::now() + UPLOAD_WS_TIMEOUT;
        let mut replay_idx = 0usize;
        let first_delay = replay_delays.first().copied().unwrap_or(repeat_delay);
        let mut next_replay_at = tokio::time::Instant::now() + first_delay;

        loop {
            if let Some(flag) = cancel
                && flag.load(Ordering::Acquire)
            {
                self.remove_upload_waiter(fid);
                return Err(ZaloError::Cancelled);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                self.remove_upload_waiter(fid);
                return Err(ZaloError::Timeout(format!(
                    "Timed out waiting for WS file_done for fileId {fid}"
                )));
            }
            if now >= next_replay_at {
                let mut replay_fut = std::pin::pin!(replay_fn());
                let replay_res = loop {
                    if let Some(flag) = cancel
                        && flag.load(Ordering::Acquire)
                    {
                        self.remove_upload_waiter(fid);
                        return Err(ZaloError::Cancelled);
                    }
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if remaining.is_zero() {
                        self.remove_upload_waiter(fid);
                        return Err(ZaloError::Timeout(format!(
                            "Timed out waiting for WS file_done for fileId {fid}"
                        )));
                    }
                    let step = if cancel.is_some() {
                        remaining.min(UPLOAD_CANCEL_POLL_INTERVAL)
                    } else {
                        remaining
                    };
                    tokio::select! {
                        res = &mut waiter => {
                            return match res {
                                Ok(done) => Ok(done),
                                Err(_) => {
                                    self.remove_upload_waiter(fid);
                                    Err(ZaloError::WebSocket(format!(
                                        "Upload completion channel dropped for fileId {fid}"
                                    )))
                                }
                            };
                        }
                        r = &mut replay_fut => break r,
                        _ = tokio::time::sleep(step) => {}
                    }
                };
                match replay_res {
                    Ok(Some(done)) => {
                        self.remove_upload_waiter(fid);
                        return Ok(done);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::debug!(fid, error = %err, "Upload last-chunk replay failed; continuing wait");
                    }
                }
                replay_idx += 1;
                let next_delay = replay_delays
                    .get(replay_idx)
                    .copied()
                    .unwrap_or(repeat_delay);
                next_replay_at = tokio::time::Instant::now() + next_delay;
                continue;
            }

            let wait_dur = next_replay_at.min(deadline).saturating_duration_since(now);
            let step = if cancel.is_some() {
                wait_dur.min(UPLOAD_CANCEL_POLL_INTERVAL)
            } else {
                wait_dur
            };
            tokio::select! {
                res = &mut waiter => {
                    return match res {
                        Ok(done) => Ok(done),
                        Err(_) => {
                            self.remove_upload_waiter(fid);
                            Err(ZaloError::WebSocket(format!(
                                "Upload completion channel dropped for fileId {fid}"
                            )))
                        }
                    };
                }
                _ = tokio::time::sleep(step) => {}
            }
        }
    }

    /// Forwards a structured message (text, photo, file, sticker, video, or link) to one or more threads.
    pub async fn forward_message(
        &self,
        input: &ForwardMessageInput,
        thread_ids: &[&str],
        thread_type: ThreadType,
    ) -> Result<ForwardMessageResponse> {
        self.forward_message_inner(input, thread_ids, thread_type, None)
            .await
    }

    /// Forwards a structured message with an optional quoted reply.
    pub async fn forward_message_with_quote(
        &self,
        input: &ForwardMessageInput,
        thread_ids: &[&str],
        thread_type: ThreadType,
        quote: Option<&QuoteInput>,
    ) -> Result<ForwardMessageResponse> {
        self.forward_message_inner(input, thread_ids, thread_type, quote)
            .await
    }

    async fn forward_message_inner(
        &self,
        input: &ForwardMessageInput,
        thread_ids: &[&str],
        thread_type: ThreadType,
        quote: Option<&QuoteInput>,
    ) -> Result<ForwardMessageResponse> {
        if thread_ids.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_ids".into()));
        }
        if !input.msg_info.is_object() {
            return Err(ZaloError::InvalidArgument(
                "Forward msg_info must be a JSON object".into(),
            ));
        }

        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let is_group = thread_type == ThreadType::Group;
        let url_str = match thread_type {
            ThreadType::User => format!("{file_base}/api/message/forward"),
            ThreadType::Group => format!("{file_base}/api/group/forward"),
        };

        let base_client_id = input
            .client_id
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let ttl = input.ttl.unwrap_or(0);
        let (msg_info_str, decor_log_str, ext_msg_prop_str) = build_forward_wire_fields(input)?;

        let mut combined = ForwardMessageResponse::default();
        for (idx, tid) in thread_ids.iter().enumerate() {
            let clean_tid = normalize_forward_target(tid, thread_type)?;
            let cid = base_client_id + idx as i64;
            let mut params = serde_json::Map::new();
            match thread_type {
                ThreadType::User => {
                    params.insert("toId".into(), serde_json::json!(clean_tid));
                    params.insert("imei".into(), serde_json::json!(self.imei()));
                }
                ThreadType::Group => {
                    params.insert("grid".into(), serde_json::json!(clean_tid));
                    params.insert("visibility".into(), serde_json::json!(0));
                }
            }
            params.insert("clientId".into(), serde_json::json!(cid));
            params.insert("ttl".into(), serde_json::json!(ttl));
            params.insert("msgType".into(), serde_json::json!(input.msg_type));
            params.insert("msgInfo".into(), serde_json::json!(msg_info_str));
            if let Some(ref decor) = decor_log_str {
                params.insert("decorLog".into(), serde_json::json!(decor));
            }
            if let Some(ref ext) = ext_msg_prop_str {
                params.insert("extMsgProp".into(), serde_json::json!(ext));
            }
            if let Some(q) = quote {
                apply_quote(&mut params, q, is_group)?;
            }
            apply_urgency(&mut params, input.urgency);

            match self
                .post_encrypted_value(
                    &url_str,
                    &serde_json::Value::Object(params),
                    &[("nretry", "0")],
                )
                .await
            {
                Ok(val) => merge_forward_response_value(&mut combined, val, &[cid]),
                Err(ZaloError::Api { code, .. }) if thread_ids.len() > 1 => {
                    combined.fail.push(ForwardMessageFail {
                        client_id: cid.to_string(),
                        error_code: code.map_or_else(|| "unknown".into(), |c| c.to_string()),
                    });
                }
                Err(err) => return Err(err),
            }
        }

        Ok(combined)
    }

    /// Forwards a structured message in batches using `/api/message/mforward` or `/api/group/mforward`.
    pub async fn forward_messages_batch(
        &self,
        input: &ForwardMessageInput,
        thread_ids: &[&str],
        thread_type: ThreadType,
    ) -> Result<ForwardMessageResponse> {
        if thread_ids.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_ids".into()));
        }
        if !input.msg_info.is_object() {
            return Err(ZaloError::InvalidArgument(
                "Forward msg_info must be a JSON object".into(),
            ));
        }

        let clean_tids: Vec<String> = thread_ids
            .iter()
            .map(|tid| normalize_forward_target(tid, thread_type).map(str::to_string))
            .collect::<Result<Vec<_>>>()?;

        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = match thread_type {
            ThreadType::User => format!("{file_base}/api/message/mforward"),
            ThreadType::Group => format!("{file_base}/api/group/mforward"),
        };

        let base_client_id = input
            .client_id
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let ttl = input.ttl.unwrap_or(0);
        let (msg_info_str, decor_log_str, ext_msg_prop_str) = build_forward_wire_fields(input)?;

        let mut combined = ForwardMessageResponse::default();
        let mut next_offset = 0i64;
        let total_chunks = clean_tids.len().div_ceil(MAX_MESSAGES_PER_SEND);

        for chunk in clean_tids.chunks(MAX_MESSAGES_PER_SEND) {
            let chunk_start_cid = base_client_id + next_offset;
            let chunk_cids: Vec<i64> = (0..chunk.len())
                .map(|idx| chunk_start_cid + idx as i64)
                .collect();
            next_offset += chunk.len() as i64;

            let params = build_forward_batch_params(
                chunk,
                &chunk_cids,
                thread_type,
                input.msg_type,
                &msg_info_str,
                ttl,
                chunk_start_cid,
                self.imei(),
                decor_log_str.as_deref(),
                ext_msg_prop_str.as_deref(),
                input.urgency,
            );

            match self
                .post_encrypted_value(&url_str, &params, &[("nretry", "0")])
                .await
            {
                Ok(val) => merge_forward_response_value(&mut combined, val, &chunk_cids),
                Err(ZaloError::Api { code, .. }) if total_chunks > 1 => {
                    let code_str = code.map_or_else(|| "unknown".into(), |c| c.to_string());
                    for cid in chunk_cids {
                        combined.fail.push(ForwardMessageFail {
                            client_id: cid.to_string(),
                            error_code: code_str.clone(),
                        });
                    }
                }
                Err(err) => return Err(err),
            }
        }

        Ok(combined)
    }

    /// Convenience wrapper forwarding a plain text payload (`msgType = 8`).
    pub async fn forward_text_message(
        &self,
        payload: &ForwardMessagePayload,
        thread_ids: &[&str],
        thread_type: ThreadType,
    ) -> Result<ForwardMessageResponse> {
        let input = ForwardMessageInput::from(payload);
        self.forward_message(&input, thread_ids, thread_type).await
    }

    /// Sends a Zalo contact card (`contact_uid`) to a user or group thread.
    pub async fn send_contact_card(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        contact_uid: &str,
        client_id: Option<i64>,
        ttl: Option<i64>,
    ) -> Result<serde_json::Value> {
        self.send_contact_card_with_qr(
            thread_id,
            thread_type,
            contact_uid,
            None,
            client_id,
            ttl,
        )
        .await
    }

    /// Sends a Zalo contact card (`contact_uid`) with an optional QR code URL to a user or group thread.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_contact_card_with_qr(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        contact_uid: &str,
        qr_code_url: Option<&str>,
        client_id: Option<i64>,
        ttl: Option<i64>,
    ) -> Result<serde_json::Value> {
        let clean_tid = match thread_type {
            ThreadType::Group => thread_id.strip_prefix('g').unwrap_or(thread_id).trim(),
            ThreadType::User => thread_id.trim(),
        };
        let clean_contact_uid = contact_uid.trim();
        if clean_tid.is_empty() || clean_contact_uid.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id or contact_uid".into(),
            ));
        }
        let cid = client_id.unwrap_or_else(|| Utc::now().timestamp_millis());
        let ttl_val = ttl.unwrap_or(0);
        let qr_url = qr_code_url.map_or("", str::trim);
        let url_str = match thread_type {
            ThreadType::User => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                format!("{base}/api/message/contact")
            }
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                format!("{base}/api/group/contact")
            }
        };
        let params = build_contact_card_params(
            clean_tid,
            thread_type,
            clean_contact_uid,
            qr_url,
            cid,
            ttl_val,
            self.imei(),
        );
        self.post_encrypted_value(&url_str, &params, &[("nretry", "0")])
            .await
    }

    /// Sends a typing indicator event to a user or group thread.
    pub async fn send_typing_event(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        dest_type: DestType,
    ) -> Result<StatusResponse> {
        self.send_typing_event_raw(thread_id, thread_type, dest_type as i32)
            .await
    }

    /// Sends a typing indicator event with an explicit numeric `destType` (e.g. `5` for OA 1:1, `3` for user).
    pub async fn send_typing_event_with_dest_type(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        dest_type: i32,
    ) -> Result<()> {
        let _ = self
            .send_typing_event_raw(thread_id, thread_type, dest_type)
            .await?;
        Ok(())
    }

    async fn send_typing_event_raw(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        dest_type: i32,
    ) -> Result<StatusResponse> {
        if thread_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }

        let url_str = match thread_type {
            ThreadType::User => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                format!("{base}/api/message/typing")
            }
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                format!("{base}/api/group/typing")
            }
        };

        let mut params = serde_json::Map::new();
        match thread_type {
            ThreadType::User => {
                params.insert("toid".into(), serde_json::json!(thread_id));
                params.insert("destType".into(), serde_json::json!(dest_type));
            }
            ThreadType::Group => {
                params.insert("grid".into(), serde_json::json!(thread_id));
            }
        }
        params.insert("imei".into(), serde_json::json!(self.imei()));

        let val = self
            .post_encrypted_value(&url_str, &serde_json::Value::Object(params), &[])
            .await?;
        parse_status_response(val)
    }

    /// Marks up to 50 messages in the same thread as seen (`seenv2`).
    pub async fn send_seen_event(
        &self,
        messages: &[ReceiptMessageParam],
        thread_type: ThreadType,
    ) -> Result<StatusResponse> {
        if messages.is_empty() || messages.len() > MAX_MESSAGES_PER_SEND {
            return Err(ZaloError::InvalidArgument(format!(
                "messages must contain between 1 and {MAX_MESSAGES_PER_SEND} items"
            )));
        }

        let is_group = thread_type == ThreadType::Group;
        let thread_id = if is_group {
            messages[0].id_to.trim_start_matches('g')
        } else {
            messages[0].uid_from.as_str()
        };

        let mut data_arr = Vec::with_capacity(messages.len());
        for msg in messages {
            let cur = if is_group {
                msg.id_to.trim_start_matches('g')
            } else {
                msg.uid_from.as_str()
            };
            if cur != thread_id {
                return Err(ZaloError::InvalidArgument(
                    "All messages must belong to the same thread".into(),
                ));
            }
            data_arr.push(receipt_item_json(self.uid(), msg, is_group));
        }

        let mut msg_infos = serde_json::Map::new();
        msg_infos.insert("data".into(), serde_json::Value::Array(data_arr));
        msg_infos.insert(
            if is_group { "grid" } else { "senderId" }.into(),
            serde_json::json!(thread_id),
        );

        let mut params = serde_json::Map::new();
        params.insert(
            "msgInfos".into(),
            serde_json::json!(serde_json::Value::Object(msg_infos).to_string()),
        );
        params.insert("imei".into(), serde_json::json!(self.imei()));

        let (hosts, fallback_domain, path) = match thread_type {
            ThreadType::User => (
                &self.service_map().chat,
                "chat",
                "/api/message/seenv2",
            ),
            ThreadType::Group => (
                &self.service_map().group,
                "group",
                "/api/group/seenv2",
            ),
        };

        let val = self
            .post_encrypted_value_with_failover(
                hosts,
                fallback_domain,
                path,
                &serde_json::Value::Object(params),
                &[("nretry", "0")],
            )
            .await?;
        parse_status_response(val)
    }

    /// Acknowledges message delivery (`deliveredv2`) for up to 50 messages.
    pub async fn send_delivered_event(
        &self,
        is_seen: bool,
        messages: &[ReceiptMessageParam],
        thread_type: ThreadType,
    ) -> Result<StatusResponse> {
        if messages.is_empty() || messages.len() > MAX_MESSAGES_PER_SEND {
            return Err(ZaloError::InvalidArgument(format!(
                "messages must contain between 1 and {MAX_MESSAGES_PER_SEND} items"
            )));
        }

        let is_group = thread_type == ThreadType::Group;
        let id_to = if is_group {
            messages[0].id_to.trim_start_matches('g')
        } else {
            messages[0].id_to.as_str()
        };
        if is_group
            && !messages
                .iter()
                .all(|m| m.id_to.trim_start_matches('g') == id_to)
        {
            return Err(ZaloError::InvalidArgument(
                "All messages must have the same id_to for Group thread".into(),
            ));
        }

        let data_arr: Vec<serde_json::Value> = messages
            .iter()
            .map(|msg| receipt_item_json(self.uid(), msg, is_group))
            .collect();

        let mut msg_infos = serde_json::Map::new();
        msg_infos.insert("seen".into(), serde_json::json!(if is_seen { 1 } else { 0 }));
        msg_infos.insert("data".into(), serde_json::Value::Array(data_arr));
        if is_group {
            msg_infos.insert("grid".into(), serde_json::json!(id_to));
        }

        let mut params = serde_json::Map::new();
        params.insert(
            "msgInfos".into(),
            serde_json::json!(serde_json::Value::Object(msg_infos).to_string()),
        );
        if is_group {
            params.insert("imei".into(), serde_json::json!(self.imei()));
        }

        let (hosts, fallback_domain, path) = match thread_type {
            ThreadType::User => (
                &self.service_map().chat,
                "chat",
                "/api/message/deliveredv2",
            ),
            ThreadType::Group => (
                &self.service_map().group,
                "group",
                "/api/group/deliveredv2",
            ),
        };

        let val = self
            .post_encrypted_value_with_failover(
                hosts,
                fallback_domain,
                path,
                &serde_json::Value::Object(params),
                &[],
            )
            .await?;
        if val.is_string() || val.is_null() {
            return Ok(StatusResponse { status: 0 });
        }
        Ok(serde_json::from_value(val)?)
    }

    /// Queries message delivery/read status (`POST /api/message/getStatusMsg` or `/api/group/getStatusMsg`).
    ///
    /// For `ThreadType::Group`, `ids` are group member UIDs (`seen`/`deliver` message-ID watermarks
    /// per member come back in `statusInfos`). For `ThreadType::User`, `ids` may be empty.
    pub async fn get_message_status(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        ids: &[String],
    ) -> Result<Vec<MessageDeliveryStatus>> {
        let is_group = thread_type == ThreadType::Group;
        let clean_tid = if is_group {
            thread_id.trim().trim_start_matches('g')
        } else {
            thread_id.trim()
        };
        if clean_tid.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id for get_message_status".into(),
            ));
        }
        if is_group && ids.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "ids must not be empty for group get_message_status".into(),
            ));
        }

        let mut entry = serde_json::Map::new();
        entry.insert("tId".into(), serde_json::json!(clean_tid));
        if is_group {
            entry.insert("ids".into(), serde_json::json!(ids));
        }
        let param_str = serde_json::json!({
            "data": [serde_json::Value::Object(entry)]
        })
        .to_string();
        let body = serde_json::json!({ "param": param_str });

        let (hosts, fallback_domain, path) = match thread_type {
            ThreadType::User => (
                &self.service_map().chat,
                "chat",
                "/api/message/getStatusMsg",
            ),
            ThreadType::Group => (
                &self.service_map().group,
                "group",
                "/api/group/getStatusMsg",
            ),
        };
        let val = self
            .post_encrypted_value_with_failover(hosts, fallback_domain, path, &body, &[])
            .await?;
        parse_message_status_response(val)
    }

    /// Fetches starred / important messages (`GET /api/message/fetchImportant`).
    pub async fn fetch_important_messages(
        &self,
        limit: u32,
        last_id: Option<&str>,
        newest_id: Option<&str>,
    ) -> Result<ImportantMessagesPage> {
        let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
        let url_str = format!("{base}/api/message/fetchImportant");
        let mut params = serde_json::Map::new();
        params.insert("limit".into(), serde_json::json!(limit));
        params.insert("uid".into(), serde_json::json!(self.uid()));
        if let Some(lid) = last_id.map(str::trim).filter(|s| !s.is_empty()) {
            params.insert("lastId".into(), serde_json::json!(lid));
        }
        if let Some(nid) = newest_id.map(str::trim).filter(|s| !s.is_empty()) {
            params.insert("newestId".into(), serde_json::json!(nid));
        }
        let val = self
            .get_encrypted_value(&url_str, &serde_json::Value::Object(params), &[])
            .await?;
        parse_important_messages_response(self.uid(), val)
    }

    /// Syncs media action state across devices (`POST /api/sync_action/media`, max 50 items).
    pub async fn sync_media_action(&self, items: &[SyncMediaActionItem]) -> Result<StatusResponse> {
        if items.is_empty() || items.len() > MAX_MESSAGES_PER_SEND {
            return Err(ZaloError::InvalidArgument(format!(
                "items must contain between 1 and {MAX_MESSAGES_PER_SEND} entries"
            )));
        }
        let normalized: Vec<serde_json::Value> = items
            .iter()
            .map(|item| {
                let raw_from = item.from_uid.trim();
                let from_uid = if raw_from.is_empty() || raw_from == "0" {
                    self.uid()
                } else {
                    raw_from
                };
                let dest_id = if item.is_group {
                    item.dest_id.trim().trim_start_matches('g')
                } else {
                    item.dest_id.trim()
                };
                serde_json::json!({
                    "fromUid": from_uid,
                    "destId": dest_id,
                    "isGroup": item.is_group,
                    "cmi": item.cmi,
                })
            })
            .collect();
        let sync_list_str = serde_json::Value::Array(normalized).to_string();
        let body = serde_json::json!({
            "syncList": sync_list_str,
            "imei": self.imei(),
        });
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().sync_action, "sync_action")?;
        let url_str = format!("{base}/api/sync_action/media");
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_status_response(val)
    }

    /// Parses link metadata for a rich link preview (`/api/message/parselink`).
    pub async fn parse_link(&self, link: &str) -> Result<ParsedLinkResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = format!("{base}/api/message/parselink");
        let params = serde_json::json!({
            "link": link,
            "version": 1,
            "imei": self.imei(),
        });
        self.get_encrypted_json(&url_str, &params, &[]).await
    }

    /// Parses (or reuses pre-parsed metadata) and sends a rich link preview message to a user or group thread.
    pub async fn send_link(
        &self,
        options: &SendLinkOptions,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<SendLinkResponse> {
        let parsed_data = match &options.parsed {
            Some(p) => p.clone(),
            None => self.parse_link(&options.link).await?.data,
        };
        let client_id = options
            .client_id
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let lang = if self.language().trim().is_empty() {
            "vi"
        } else {
            self.language()
        };
        let params = build_send_link_params(
            options,
            &parsed_data,
            thread_id,
            thread_type,
            client_id,
            self.imei(),
            lang,
        )?;

        let url_str = match thread_type {
            ThreadType::User => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                format!("{base}/api/message/link")
            }
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                format!("{base}/api/group/sendlink")
            }
        };

        self.post_encrypted_json(&url_str, &params, &[("nretry", "0")])
            .await
    }

    async fn get_encrypted_value_with_headers(
        &self,
        base_url: &str,
        params: &serde_json::Value,
        extra_query: &[(&str, &str)],
        extra_headers: Option<HeaderMap>,
    ) -> Result<serde_json::Value> {
        let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let mut query = Vec::with_capacity(1 + extra_query.len());
        query.push(("params", encrypted.as_str()));
        query.extend_from_slice(extra_query);
        let url = self.http.make_url(base_url, &query, true)?;
        let resp = self.http.get(url, extra_headers).await?;
        self.http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await
    }

    /// Fetches paginated cloud message history for a group or "My Cloud" (`is_oa = true`).
    pub async fn get_cloud_message(
        &self,
        group_id: &str,
        last_msg_id: Option<&str>,
        options: &GetCloudMessageOptions,
    ) -> Result<GetCloudMessageResponse> {
        if group_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing group_id".into()));
        }
        let clean_gid = group_id.strip_prefix('g').unwrap_or(group_id).trim();
        let base = ZpwServiceMap::pick(
            &self.service_map().group_cloud_message,
            "group_cloud_message",
        )?;
        let url_str = if options.is_old {
            format!("{base}/api/cm/getoldv2")
        } else {
            format!("{base}/api/cm/getrecentv2")
        };

        for attempt in 0..=2u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            let mut retry_opts;
            let attempt_opts = if attempt == 0 {
                options
            } else {
                retry_opts = options.clone();
                retry_opts.src = CLOUD_MSG_SRC_RETRY_API;
                &retry_opts
            };
            let eff_src = effective_cloud_msg_src(attempt_opts.src);
            let params = build_cloud_message_params(clean_gid, last_msg_id, attempt_opts, self.imei());
            let nretry_str = attempt.to_string();

            let val = match self
                .get_encrypted_value_with_headers(
                    &url_str,
                    &params,
                    &[("nretry", nretry_str.as_str())],
                    None,
                )
                .await
            {
                Ok(v) => v,
                Err(ZaloError::Api {
                    code: Some(-1002), ..
                }) if attempt < 2 => {
                    tracing::debug!(
                        group_id = clean_gid,
                        attempt,
                        "get_cloud_message returned -1002 (SERVER_YAWNING), retrying"
                    );
                    continue;
                }
                Err(ZaloError::Api {
                    code: Some(10002), ..
                }) => {
                    tracing::debug!(
                        group_id = clean_gid,
                        is_old = options.is_old,
                        last_msg_id = ?last_msg_id,
                        is_oa = options.is_oa,
                        "get_cloud_message returned 10002 (empty)"
                    );
                    return Ok(GetCloudMessageResponse::default());
                }
                Err(err) => return Err(err),
            };

            let parsed = parse_cloud_message_response(self.uid(), clean_gid, options.is_oa, val)?;
            if parsed.error == -1002 && attempt < 2 {
                tracing::debug!(
                    group_id = clean_gid,
                    attempt,
                    "get_cloud_message parsed error -1002 (SERVER_YAWNING), retrying"
                );
                continue;
            }

            if options.is_old
                || parsed.has_more == 0
                || parsed.is_filtered != 0
                || parsed.is_filtered_by_phase != 0
                || parsed.is_filtered_by_time_join != 0
            {
                tracing::info!(
                    group_id = clean_gid,
                    is_old_req = options.is_old,
                    req_cursor = ?last_msg_id,
                    src = eff_src,
                    error = parsed.error,
                    msgs = parsed.messages.len(),
                    has_more = parsed.has_more,
                    resp_is_old = parsed.is_old,
                    last_msg_id = %parsed.last_msg_id,
                    min_msg_id = %parsed.min_msg_id,
                    is_filtered = parsed.is_filtered,
                    is_filtered_by_phase = parsed.is_filtered_by_phase,
                    is_filtered_by_time_join = parsed.is_filtered_by_time_join,
                    ts_join_group = ?parsed.ts_join_group,
                    "get_cloud_message page metadata"
                );
            }
            return Ok(parsed);
        }

        unreachable!("loop 0..=2 always returns on attempt == 2")
    }

    /// Fetches cloud messages surrounding `global_msg_id` (`msgJump = 1`, `/api/cm/rgetv2`).
    pub async fn get_cloud_message_jump(
        &self,
        group_id: &str,
        global_msg_id: &str,
        count: u32,
        is_oa: bool,
    ) -> Result<GetCloudMessageResponse> {
        let clean_gid = group_id.strip_prefix('g').unwrap_or(group_id).trim();
        let clean_msg_id = global_msg_id.trim();
        if clean_gid.is_empty() || clean_msg_id.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing group_id or global_msg_id for get_cloud_message_jump".into(),
            ));
        }
        let base = ZpwServiceMap::pick(
            &self.service_map().group_cloud_message,
            "group_cloud_message",
        )?;
        let url_str = format!("{base}/api/cm/rgetv2");
        let params = build_cloud_message_jump_params(clean_gid, clean_msg_id, count, is_oa);
        let val = match self
            .get_encrypted_value_with_headers(&url_str, &params, &[("nretry", "0")], None)
            .await
        {
            Ok(v) => v,
            Err(ZaloError::Api {
                code: Some(10002), ..
            }) => return Ok(GetCloudMessageResponse::default()),
            Err(err) => return Err(err),
        };
        parse_cloud_message_response(self.uid(), clean_gid, is_oa, val)
    }

    /// Batch-syncs recent cloud messages across multiple group IDs (`/api/cm/mget`), chunked `<= 20` per request.
    pub async fn sync_cloud_messages_batch(
        &self,
        group_ids: &[String],
    ) -> Result<CloudBatchMessagesResponse> {
        let clean_ids: Vec<&str> = group_ids
            .iter()
            .map(|id| id.strip_prefix('g').unwrap_or(id.as_str()).trim())
            .filter(|id| !id.is_empty())
            .collect();
        if clean_ids.is_empty() {
            return Ok(CloudBatchMessagesResponse::default());
        }
        let base = ZpwServiceMap::pick(
            &self.service_map().group_cloud_message,
            "group_cloud_message",
        )?;
        let url_str = format!("{base}/api/cm/mget");
        let mut merged = CloudBatchMessagesResponse::default();
        for chunk in clean_ids.chunks(CLOUD_BATCH_CHUNK_SIZE) {
            let params = serde_json::json!({
                "groupIds": chunk,
            });
            let val = match self
                .get_encrypted_value_with_headers(&url_str, &params, &[], Some(nretry_headers()))
                .await
            {
                Ok(v) => v,
                Err(ZaloError::Api {
                    code: Some(10002), ..
                }) => continue,
                Err(err) => return Err(err),
            };
            let batch = parse_cloud_batch_messages(self.uid(), val)?;
            for (gid, msgs) in batch.groups {
                merged.groups.entry(gid).or_default().extend(msgs);
            }
            for (gid, undos) in batch.undos {
                merged.undos.entry(gid).or_default().extend(undos);
            }
        }
        Ok(merged)
    }

    /// Uploads a persistent quick-message photo (`POST /api/product/upload/photo`, `featureId: 1`, no `&type=` query param).
    pub async fn upload_quick_message_photo(
        &self,
        file_name: &str,
        bytes: &[u8],
        toid: &str,
    ) -> Result<QuickMessageUploadedPhoto> {
        let clean_name = file_name.trim();
        let clean_toid = toid.trim();
        if clean_name.is_empty() || bytes.is_empty() || clean_toid.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing file_name, bytes, or toid for upload_quick_message_photo".into(),
            ));
        }

        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let upload_url = format!("{file_base}/api/product/upload/photo");
        let sharefile = &self.server_info().settings.features.sharefile;
        let chunk_size = if sharefile.chunk_size_file > 0 {
            sharefile.chunk_size_file as usize
        } else {
            512 * 1024
        };

        let total_size = bytes.len() as u64;
        let total_chunks = bytes.len().div_ceil(chunk_size);
        let client_id = Utc::now().timestamp_millis();

        #[derive(Debug, Deserialize)]
        struct RawQuickUploadResp {
            #[serde(default)]
            finished: serde_json::Value,
            #[serde(rename = "isFinish", default)]
            is_finish: serde_json::Value,
            #[serde(rename = "photoId", default, deserialize_with = "de_i64_from_any")]
            photo_id: i64,
            #[serde(rename = "normalUrl", default, deserialize_with = "de_string_from_any")]
            normal_url: String,
            #[serde(rename = "thumbUrl", default, deserialize_with = "de_string_from_any")]
            thumb_url: String,
            #[serde(rename = "hdUrl", default, deserialize_with = "de_string_from_any")]
            hd_url: String,
            #[serde(rename = "fileUrl", default, deserialize_with = "de_string_from_any")]
            file_url: String,
        }

        let mut uploaded: Option<QuickMessageUploadedPhoto> = None;
        for chunk_idx in 0..total_chunks {
            let start = chunk_idx * chunk_size;
            let end = ((chunk_idx + 1) * chunk_size).min(bytes.len());
            let slice = bytes[start..end].to_vec();

            let params = build_quick_message_upload_chunk_params(
                clean_name,
                clean_toid,
                client_id,
                total_size,
                total_chunks,
                chunk_idx + 1,
                self.imei(),
            );
            let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
            let res: RawQuickUploadResp = post_chunk_with_retry(None, || async {
                let url = self
                    .http
                    .make_url(&upload_url, &[("params", &encrypted)], true)?;
                let part = Part::bytes(slice.clone())
                    .file_name(clean_name.to_string())
                    .mime_str("application/octet-stream")
                    .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
                let form = Form::new().part("chunkContent", part);
                let resp = self.http.post_multipart(url, form, None).await?;
                self.http
                    .resolve_zalo_json(resp, Some(self.secret_key()))
                    .await
            })
            .await?;

            let is_done = value_is_truthy(&res.finished)
                || value_is_truthy(&res.is_finish)
                || (res.photo_id > 0
                    && (!res.normal_url.is_empty()
                        || !res.hd_url.is_empty()
                        || !res.file_url.is_empty()));
            if is_done || chunk_idx + 1 == total_chunks {
                let normal_url = if !res.normal_url.is_empty() {
                    res.normal_url
                } else {
                    res.file_url.clone()
                };
                let hd_url = if !res.hd_url.is_empty() {
                    res.hd_url
                } else {
                    normal_url.clone()
                };
                let thumb_url = if !res.thumb_url.is_empty() {
                    res.thumb_url
                } else {
                    normal_url.clone()
                };
                if res.photo_id > 0 || !normal_url.is_empty() {
                    uploaded = Some(QuickMessageUploadedPhoto {
                        photo_id: res.photo_id,
                        normal_url,
                        thumb_url,
                        hd_url,
                    });
                }
            }
        }

        uploaded.ok_or_else(|| {
            ZaloError::api(
                None,
                format!("Quick message photo upload finished {total_chunks} chunk(s) without photo metadata"),
            )
        })
    }

    /// Scans a download/link URL for safety (`/api/message/scanurl`).
    pub async fn scan_url(&self, url: &str) -> Result<bool> {
        let clean_url = url.trim();
        if clean_url.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing url for scan_url".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = format!("{base}/api/message/scanurl");
        let body = serde_json::json!({ "url": clean_url });
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        Ok(parse_scan_url_is_safe(&val))
    }

    /// Renews expiring CDN URLs for media before forwarding (`/api/message/renewlink`).
    pub async fn renew_media_link(
        &self,
        to_id: &str,
        thread_type: ThreadType,
        is_cloud: bool,
        msg_type: &str,
        content_json: &str,
        client_id: i64,
    ) -> Result<serde_json::Value> {
        let clean_to = to_id.strip_prefix('g').unwrap_or(to_id).trim();
        let clean_type = msg_type.trim();
        if clean_to.is_empty() || clean_type.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing to_id or msg_type for renew_media_link".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = format!("{base}/api/message/renewlink");
        let body = build_renew_media_link_params(
            clean_to,
            thread_type,
            is_cloud,
            clean_type,
            content_json,
            client_id,
            self.imei(),
        );
        self.post_encrypted_value(&url_str, &body, &[]).await
    }

    /// Translates message text via Zalo AI Features (`/api/aifeatures/translate/v1/manual`).
    pub async fn translate_message(
        &self,
        req_id: &str,
        thread_id: &str,
        thread_type: ThreadType,
        src_lang: &str,
        des_lang: &str,
        text: &str,
    ) -> Result<String> {
        let clean_req = req_id.trim();
        let clean_thread = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        let clean_src = src_lang.trim();
        let clean_des = des_lang.trim();
        if clean_req.is_empty()
            || clean_thread.is_empty()
            || clean_src.is_empty()
            || clean_des.is_empty()
            || text.is_empty()
        {
            return Err(ZaloError::InvalidArgument(
                "Missing required argument(s) for translate_message".into(),
            ));
        }
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().ai_features, "ai_features")?;
        let url_str = format!("{base}/api/aifeatures/translate/v1/manual");
        let body = build_translate_message_params(
            clean_req,
            clean_thread,
            thread_type,
            clean_src,
            clean_des,
            text,
        );
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_translate_response(&val)
    }

    /// Fetches auto-translation settings for a conversation (`/api/aifeatures/translate/v1/setting`).
    pub async fn get_translate_setting(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
    ) -> Result<TranslateSetting> {
        let clean_thread = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_thread.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id for get_translate_setting".into(),
            ));
        }
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().ai_features, "ai_features")?;
        let url_str = format!("{base}/api/aifeatures/translate/v1/setting");
        let val = self.get_plain_value(&url_str).await?;
        parse_translate_setting_response(&val, clean_thread, thread_type)
    }

    /// Updates auto-translation settings for a conversation (`/api/aifeatures/translate/v1/setting`).
    pub async fn update_translate_setting(
        &self,
        setting: &TranslateSetting,
    ) -> Result<StatusResponse> {
        let clean_thread = setting
            .thread_id
            .strip_prefix('g')
            .unwrap_or(&setting.thread_id)
            .trim();
        if clean_thread.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id for update_translate_setting".into(),
            ));
        }
        let body = build_update_translate_setting_params(clean_thread, setting)?;
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().ai_features, "ai_features")?;
        let url_str = format!("{base}/api/aifeatures/translate/v1/setting");
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_status_response(val)
    }

    /// Requests asynchronous auto-translation for incoming messages (`POST /api/aifeatures/translate/v1/auto`).
    pub async fn translate_auto_v1(
        &self,
        req_id: &str,
        thread_id: &str,
        thread_type: ThreadType,
        src_lang: &str,
        des_lang: &str,
        msgs: &[TranslateAutoMsgInput],
    ) -> Result<StatusResponse> {
        let clean_req = req_id.trim();
        let clean_thread = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        let clean_src = src_lang.trim();
        let clean_des = des_lang.trim();
        if clean_req.is_empty()
            || clean_thread.is_empty()
            || clean_src.is_empty()
            || clean_des.is_empty()
            || msgs.is_empty()
        {
            return Err(ZaloError::InvalidArgument(
                "Missing required argument(s) for translate_auto_v1".into(),
            ));
        }
        let wire_msgs: Vec<serde_json::Value> = msgs
            .iter()
            .map(|m| {
                serde_json::json!({
                    "msgId": m.msg_id,
                    "cliMsgId": m.cli_msg_id,
                    "uidFrom": m.uid_from,
                    "text": m.text,
                    "metadata": m
                        .metadata
                        .clone()
                        .unwrap_or_else(|| serde_json::json!({ "immutableItems": [] })),
                })
            })
            .collect();
        let body = serde_json::json!({
            "reqId": clean_req,
            "threadId": clean_thread,
            "type": if thread_type == ThreadType::Group { 1 } else { 0 },
            "srcLang": clean_src,
            "desLang": clean_des,
            "msgs": wire_msgs,
        });
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().ai_features, "ai_features")?;
        let url_str = format!("{base}/api/aifeatures/translate/v1/auto");
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_status_response(val)
    }

    /// Requests asynchronous suggested translation for a message (`POST /api/aifeatures/translate/v1/suggest`).
    pub async fn translate_suggest_v1(
        &self,
        req_id: &str,
        thread_id: &str,
        thread_type: ThreadType,
        src_lang: &str,
        des_lang: &str,
        msg: &TranslateSuggestMsgInput,
    ) -> Result<StatusResponse> {
        let clean_req = req_id.trim();
        let clean_thread = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        let clean_src = src_lang.trim();
        let clean_des = des_lang.trim();
        if clean_req.is_empty()
            || clean_thread.is_empty()
            || clean_src.is_empty()
            || clean_des.is_empty()
            || msg.text.is_empty()
        {
            return Err(ZaloError::InvalidArgument(
                "Missing required argument(s) for translate_suggest_v1".into(),
            ));
        }
        let body = serde_json::json!({
            "reqId": clean_req,
            "threadId": clean_thread,
            "type": if thread_type == ThreadType::Group { 1 } else { 0 },
            "srcLang": clean_src,
            "desLang": clean_des,
            "msg": {
                "msgId": msg.msg_id,
                "cliMsgId": msg.cli_msg_id,
                "uidFrom": msg.uid_from,
                "text": msg.text,
                "metadata": msg
                    .metadata
                    .clone()
                    .unwrap_or_else(|| serde_json::json!({ "immutableItems": [] })),
            },
        });
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().ai_features, "ai_features")?;
        let url_str = format!("{base}/api/aifeatures/translate/v1/suggest");
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_status_response(val)
    }

    /// Requests asynchronous voice-to-text transcription (`/api/aifeatures/voice2text`), returning `req_id`.
    pub async fn request_voice_to_text(&self, audio_url: &str) -> Result<String> {
        let clean_url = audio_url.trim();
        if clean_url.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing audio_url for request_voice_to_text".into(),
            ));
        }
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().ai_features, "ai_features")?;
        let url_str = format!("{base}/api/aifeatures/voice2text");
        let body = serde_json::json!({ "url": clean_url });
        let val = self.post_encrypted_value(&url_str, &body, &[]).await?;
        parse_voice_to_text_req_id(&val)
    }

    /// Signals incoming call ringing state (`/api/voicecall/ringring`).
    pub async fn send_call_ring(&self, caller_id: &str, call_id: &str) -> Result<StatusResponse> {
        let clean_caller = caller_id.trim();
        let clean_call = call_id.trim();
        if clean_caller.is_empty() || clean_call.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing caller_id or call_id for send_call_ring".into(),
            ));
        }
        let base = resolve_voice_call_base(self.service_map());
        let url_str = format!("{base}/api/voicecall/ringring");
        let params = build_call_ring_params(clean_caller, clean_call, self.imei());
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Cancels an outgoing/unanswered VoIP call (`/api/voicecall/cancel`).
    pub async fn cancel_call(
        &self,
        peer_id: &str,
        call_id: &str,
        call_type: i32,
    ) -> Result<StatusResponse> {
        let clean_peer = peer_id.trim();
        let clean_call = call_id.trim();
        if clean_peer.is_empty() || clean_call.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing peer_id or call_id for cancel_call".into(),
            ));
        }
        let base = resolve_voice_call_base(self.service_map());
        let url_str = format!("{base}/api/voicecall/cancel");
        let params = build_call_cancel_params(clean_peer, clean_call, call_type, self.imei());
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Ends an active VoIP call (`/api/voicecall/endcall`).
    pub async fn end_call(&self, peer_id: &str, call_id: &str) -> Result<StatusResponse> {
        let clean_peer = peer_id.trim();
        let clean_call = call_id.trim();
        if clean_peer.is_empty() || clean_call.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing peer_id or call_id for end_call".into(),
            ));
        }
        let base = resolve_voice_call_base(self.service_map());
        let url_str = format!("{base}/api/voicecall/endcall");
        let params = build_call_end_params(clean_peer, clean_call, self.imei());
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Cancels an outgoing/unanswered group VoIP call (`/api/voicecall/group/cancel`, IPC command `12437`).
    pub async fn cancel_group_call(&self, payload: &serde_json::Value) -> Result<StatusResponse> {
        let val = self.send_voip_ipc_signal(12437, payload).await?;
        parse_status_response(val)
    }

    /// Ends an active group VoIP call (`/api/voicecall/group/endcall`, IPC command `12438`).
    pub async fn end_group_call(&self, payload: &serde_json::Value) -> Result<StatusResponse> {
        let val = self.send_voip_ipc_signal(12438, payload).await?;
        parse_status_response(val)
    }

    /// Triggers an interactive zInstant action query (`POST /api/action/query`).
    pub async fn send_zinstant_action_query(
        &self,
        dest_id: &str,
        is_group: bool,
        query_src: &str,
        query_data: &str,
        tracking_data: &str,
    ) -> Result<serde_json::Value> {
        let clean_dest = if is_group {
            dest_id.strip_prefix('g').unwrap_or(dest_id).trim()
        } else {
            dest_id.trim()
        };
        if clean_dest.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing dest_id for send_zinstant_action_query".into(),
            ));
        }
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().push_act, "push_act")?;
        let url_str = format!("{base}/api/action/query");
        let params = serde_json::json!({
            "destType": if is_group { 1 } else { 0 },
            "destId": clean_dest,
            "querySrc": query_src,
            "queryData": query_data,
            "trackingData": tracking_data,
            "imei": self.imei(),
        });
        self.post_encrypted_value(&url_str, &params, &[]).await
    }

    /// Fetches metadata for a message effect by ID (`GET /api/message/effects`).
    pub async fn get_message_effect_info(
        &self,
        effect_id: i64,
    ) -> Result<Option<MessageEffectInfo>> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/effects");
        let params = serde_json::json!({
            "effect_ids": [effect_id],
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_message_effect_info(val, effect_id)
    }

    /// Fetches seasonal message effect details by ID (`GET /api/message/effect/get`).
    pub async fn get_seasonal_effect_by_id(&self, id: i64) -> Result<SeasonalEffectInfo> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/effect/get");
        let params = serde_json::json!({
            "id": id,
            "size": 130,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_seasonal_effect_info(val)
    }

    /// Forwards a location card (`msgType = 7`) to a user or group thread.
    pub async fn forward_location_message(
        &self,
        target_id: &str,
        is_group: bool,
        client_id: i64,
        ttl: i64,
        info: &ForwardLocationInfo,
    ) -> Result<serde_json::Value> {
        let thread_type = if is_group {
            ThreadType::Group
        } else {
            ThreadType::User
        };
        let clean_tid = normalize_forward_target(target_id, thread_type)?;
        let file_base = ZpwServiceMap::pick(&self.service_map().file, "file")?;
        let url_str = if is_group {
            format!("{file_base}/api/group/forward")
        } else {
            format!("{file_base}/api/message/forward")
        };
        let cid = if client_id > 0 {
            client_id
        } else {
            Utc::now().timestamp_millis()
        };
        let msg_info = serde_json::json!({
            "appId": "",
            "desc": info.desc,
            "lat": info.lat,
            "lon": info.lon,
            "placeId": info.place_id,
            "title": info.title,
            "thumb": info.thumb,
            "href": info.href,
        })
        .to_string();

        let mut params = serde_json::Map::new();
        if is_group {
            params.insert("grid".into(), serde_json::json!(clean_tid));
            params.insert("visibility".into(), serde_json::json!(0));
        } else {
            params.insert("toId".into(), serde_json::json!(clean_tid));
            params.insert("imei".into(), serde_json::json!(self.imei()));
        }
        params.insert("clientId".into(), serde_json::json!(cid));
        params.insert("ttl".into(), serde_json::json!(ttl.max(0)));
        params.insert("msgType".into(), serde_json::json!(7));
        params.insert("msgInfo".into(), serde_json::json!(msg_info));

        self.post_encrypted_value(
            &url_str,
            &serde_json::Value::Object(params),
            &[("nretry", "0")],
        )
        .await
    }
}

fn parse_effect_json_if_str(mut val: serde_json::Value) -> Result<Option<serde_json::Value>> {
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

fn parse_message_effect_info(
    val: serde_json::Value,
    effect_id: i64,
) -> Result<Option<MessageEffectInfo>> {
    let Some(parsed) = parse_effect_json_if_str(val)? else {
        return Ok(None);
    };
    let arr_opt = match &parsed {
        serde_json::Value::Array(arr) => Some(arr),
        serde_json::Value::Object(map) => ["effects", "items", "list", "data"]
            .iter()
            .find_map(|k| map.get(*k).and_then(|v| v.as_array())),
        _ => None,
    };
    if let Some(arr) = arr_opt {
        let items: Vec<MessageEffectInfo> = arr
            .iter()
            .filter(|v| v.is_object())
            .filter_map(|v| serde_json::from_value::<MessageEffectInfo>(v.clone()).ok())
            .collect();
        return Ok(items
            .iter()
            .find(|item| item.id == effect_id)
            .cloned()
            .or_else(|| items.into_iter().next()));
    }
    if let Some(map) = parsed.as_object() {
        let id_key = effect_id.to_string();
        if let Some(entry) = map.get(&id_key).filter(|v| v.is_object()) {
            return Ok(Some(serde_json::from_value(entry.clone())?));
        }
        if let Some(inner) = map.get("effect").filter(|v| v.is_object()) {
            return Ok(Some(serde_json::from_value(inner.clone())?));
        }
        return Ok(Some(serde_json::from_value(parsed)?));
    }
    Ok(None)
}

fn parse_seasonal_effect_info(val: serde_json::Value) -> Result<SeasonalEffectInfo> {
    let Some(parsed) = parse_effect_json_if_str(val)? else {
        return Ok(SeasonalEffectInfo::default());
    };
    let candidate = ["effect", "data"]
        .iter()
        .find_map(|k| parsed.get(*k).filter(|v| v.is_object()))
        .cloned()
        .unwrap_or(parsed);
    Ok(serde_json::from_value(candidate)?)
}

fn build_send_text_message_params(
    message: &OutgoingMessage,
    thread_id: &str,
    thread_type: ThreadType,
    client_id: i64,
    imei: &str,
) -> Result<(serde_json::Value, bool)> {
    if message.msg.is_empty() {
        return Err(ZaloError::InvalidArgument("Missing message content".into()));
    }
    let is_group = thread_type == ThreadType::Group;

    let mentions_final = build_mentions_json(thread_type, &message.msg, &message.mentions)?;
    if let Some(quote) = &message.quote {
        if !quote.content.is_string() && quote.msg_type == "webchat" {
            return Err(ZaloError::InvalidArgument(
                "This kind of `webchat` quote type is not available".into(),
            ));
        }
        if quote.msg_type == "group.poll" {
            return Err(ZaloError::InvalidArgument(
                "The `group.poll` quote type is not available".into(),
            ));
        }
    }

    let mut params = serde_json::Map::new();
    params.insert("message".into(), serde_json::json!(message.msg));
    params.insert("clientId".into(), serde_json::json!(client_id));
    params.insert("ttl".into(), serde_json::json!(message.ttl.unwrap_or(0)));

    if is_group {
        params.insert("grid".into(), serde_json::json!(thread_id));
        params.insert("visibility".into(), serde_json::json!(0));
    } else {
        params.insert("toid".into(), serde_json::json!(thread_id));
    }
    params.insert("imei".into(), serde_json::json!(imei));

    let has_mentions = !mentions_final.is_empty() && is_group;
    if has_mentions {
        params.insert(
            "mentionInfo".into(),
            serde_json::json!(serde_json::to_string(&mentions_final)?),
        );
    }

    if let Some(quote) = &message.quote {
        apply_quote(&mut params, quote, is_group)?;
    }

    apply_text_properties(&mut params, &message.styles);

    apply_urgency(&mut params, message.urgency);
    Ok((serde_json::Value::Object(params), has_mentions))
}

fn apply_text_properties(
    params: &mut serde_json::Map<String, serde_json::Value>,
    styles: &[OutgoingStyle],
) {
    if styles.is_empty() {
        return;
    }
    let styles_arr: Vec<serde_json::Value> = styles
        .iter()
        .map(|s| {
            serde_json::json!({
                "start": s.start,
                "len": s.len,
                "st": s.style.wire_code(),
            })
        })
        .collect();
    let text_props = serde_json::json!({
        "styles": styles_arr,
        "ver": 0,
    });
    params.insert(
        "textProperties".into(),
        serde_json::json!(text_props.to_string()),
    );
}

enum ChunkUploadSource<'a> {
    Bytes(&'a [u8]),
    File {
        file: tokio::fs::File,
        total_size: u64,
    },
}

fn check_upload_cancelled(cancel: Option<&UploadCancelFlag>) -> Result<()> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(ZaloError::Cancelled);
    }
    Ok(())
}

fn apply_quote(
    params: &mut serde_json::Map<String, serde_json::Value>,
    quote: &SendMessageQuote,
    is_group: bool,
) -> Result<()> {
    params.insert("qmsgOwner".into(), serde_json::json!(quote.uid_from));
    params.insert("qmsgId".into(), serde_json::json!(quote.msg_id));
    params.insert("qmsgCliId".into(), serde_json::json!(quote.cli_msg_id));
    params.insert(
        "qmsgType".into(),
        serde_json::json!(get_client_message_type(&quote.msg_type)),
    );
    params.insert("qmsgTs".into(), serde_json::json!(quote.ts));
    let qmsg_text = match &quote.content {
        serde_json::Value::String(s) => s.clone(),
        _ => prepare_qmsg(quote),
    };
    params.insert("qmsg".into(), serde_json::json!(qmsg_text));
    params.insert("qmsgTTL".into(), serde_json::json!(quote.ttl));
    if (is_group || !quote.content.is_string())
        && let Some(attach) = prepare_qmsg_attach(quote)
    {
        params.insert(
            "qmsgAttach".into(),
            serde_json::json!(serde_json::to_string(&attach)?),
        );
    }
    Ok(())
}

fn normalize_forward_target(tid: &str, thread_type: ThreadType) -> Result<&str> {
    let clean_tid = match thread_type {
        ThreadType::Group => tid.strip_prefix('g').unwrap_or(tid).trim(),
        ThreadType::User => tid.trim(),
    };
    if clean_tid.is_empty() {
        return Err(ZaloError::InvalidArgument("Empty target thread_id".into()));
    }
    Ok(clean_tid)
}

fn merge_forward_response_value(
    combined: &mut ForwardMessageResponse,
    val: serde_json::Value,
    fallback_cids: &[i64],
) {
    let parsed: ForwardMessageResponse = serde_json::from_value(val.clone()).unwrap_or_default();
    if !parsed.success.is_empty() || !parsed.fail.is_empty() {
        combined.success.extend(parsed.success);
        combined.fail.extend(parsed.fail);
    } else if let Some(cid) = fallback_cids.first() {
        let msg_id = val
            .get("msgId")
            .map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        combined.success.push(ForwardMessageSuccess {
            client_id: cid.to_string(),
            msg_id,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn build_forward_batch_params(
    clean_tids: &[String],
    client_ids: &[i64],
    thread_type: ThreadType,
    msg_type: u32,
    msg_info_str: &str,
    ttl: u64,
    batch_client_id: i64,
    imei: &str,
    decor_log: Option<&str>,
    ext_msg_prop: Option<&str>,
    urgency: Option<Urgency>,
) -> serde_json::Value {
    let mut params = serde_json::Map::new();
    match thread_type {
        ThreadType::User => {
            let entries: Vec<serde_json::Value> = clean_tids
                .iter()
                .zip(client_ids.iter())
                .map(|(tid, cid)| {
                    serde_json::json!({
                        "toUid": tid,
                        "clientId": cid,
                        "ttl": ttl,
                    })
                })
                .collect();
            params.insert("toIds".into(), serde_json::Value::Array(entries));
            params.insert("imei".into(), serde_json::json!(imei));
        }
        ThreadType::Group => {
            let entries: Vec<serde_json::Value> = clean_tids
                .iter()
                .zip(client_ids.iter())
                .map(|(tid, cid)| {
                    serde_json::json!({
                        "grid": tid,
                        "clientId": cid,
                        "ttl": ttl,
                    })
                })
                .collect();
            params.insert("grids".into(), serde_json::Value::Array(entries));
        }
    }
    params.insert("totalIds".into(), serde_json::json!(clean_tids.len()));
    params.insert("clientId".into(), serde_json::json!(batch_client_id));
    params.insert("ttl".into(), serde_json::json!(ttl));
    params.insert("msgType".into(), serde_json::json!(msg_type));
    params.insert("msgInfo".into(), serde_json::json!(msg_info_str));
    if let Some(decor) = decor_log {
        params.insert("decorLog".into(), serde_json::json!(decor));
    }
    if let Some(ext) = ext_msg_prop {
        params.insert("extMsgProp".into(), serde_json::json!(ext));
    }
    apply_urgency(&mut params, urgency);
    serde_json::Value::Object(params)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_send_uploaded_file_params(
    uploaded: &UploadedFile,
    thread_id: &str,
    thread_type: ThreadType,
    ttl: u64,
    urgency: Option<Urgency>,
    cid: i64,
    imei: &str,
) -> serde_json::Value {
    build_send_uploaded_file_params_with_quote(
        uploaded,
        thread_id,
        thread_type,
        ttl,
        urgency,
        cid,
        imei,
        None,
    )
    .expect("file params without quote cannot fail")
}

#[allow(clippy::too_many_arguments)]
fn build_send_uploaded_file_params_with_quote(
    uploaded: &UploadedFile,
    thread_id: &str,
    thread_type: ThreadType,
    ttl: u64,
    urgency: Option<Urgency>,
    cid: i64,
    imei: &str,
    quote: Option<&QuoteInput>,
) -> Result<serde_json::Value> {
    build_send_uploaded_attachment_params(
        uploaded,
        thread_id,
        thread_type,
        ttl,
        urgency,
        cid,
        imei,
        quote,
        1,
        0,
        "{}",
        &uploaded.file_name,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_send_uploaded_attachment_params(
    uploaded: &UploadedFile,
    thread_id: &str,
    thread_type: ThreadType,
    ttl: u64,
    urgency: Option<Urgency>,
    cid: i64,
    imei: &str,
    quote: Option<&QuoteInput>,
    f_type: i32,
    file_count: u32,
    fdata_json: &str,
    effective_file_name: &str,
) -> Result<serde_json::Value> {
    let is_group = thread_type == ThreadType::Group;
    let mut params = serde_json::Map::new();
    params.insert("fileId".into(), serde_json::json!(uploaded.file_id));
    params.insert("checksum".into(), serde_json::json!(uploaded.checksum));
    params.insert("checksumSha".into(), serde_json::json!(""));
    params.insert(
        "extension".into(),
        serde_json::json!(file_extension(effective_file_name)),
    );
    params.insert("totalSize".into(), serde_json::json!(uploaded.total_size));
    params.insert("fileName".into(), serde_json::json!(effective_file_name));
    params.insert("clientId".into(), serde_json::json!(cid));
    params.insert("fType".into(), serde_json::json!(f_type));
    params.insert("fileCount".into(), serde_json::json!(file_count));
    params.insert("fdata".into(), serde_json::json!(fdata_json));
    if is_group {
        params.insert("grid".into(), serde_json::json!(thread_id));
    } else {
        params.insert("toid".into(), serde_json::json!(thread_id));
        params.insert("imei".into(), serde_json::json!(imei));
    }
    params.insert("fileUrl".into(), serde_json::json!(uploaded.file_url));
    params.insert("zsource".into(), serde_json::json!(-1));
    params.insert("ttl".into(), serde_json::json!(ttl));
    if let Some(q) = quote {
        apply_quote(&mut params, q, is_group)?;
    }
    apply_urgency(&mut params, urgency);
    Ok(serde_json::Value::Object(params))
}

fn normalize_folder_zip_name(raw_name: &str) -> String {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        "folder.zip".to_string()
    } else if trimmed.to_ascii_lowercase().ends_with(".zip") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.zip")
    }
}

#[allow(clippy::too_many_arguments)]
fn build_attachment_upload_chunk_params(
    thread_id: &str,
    is_group: bool,
    total_chunks: usize,
    chunk_id: usize,
    file_name: &str,
    client_id: i64,
    total_size: u64,
    imei: &str,
    is_e2ee: bool,
    ee_type: Option<&str>,
) -> serde_json::Value {
    let mut params = serde_json::Map::new();
    if is_group {
        params.insert("grid".into(), serde_json::json!(thread_id));
    } else {
        params.insert("toid".into(), serde_json::json!(thread_id));
    }
    params.insert("totalChunk".into(), serde_json::json!(total_chunks));
    params.insert("fileName".into(), serde_json::json!(file_name));
    params.insert("clientId".into(), serde_json::json!(client_id));
    params.insert("totalSize".into(), serde_json::json!(total_size));
    params.insert("imei".into(), serde_json::json!(imei));
    params.insert("isE2EE".into(), serde_json::json!(if is_e2ee { 1 } else { 0 }));
    if is_e2ee
        && let Some(et) = ee_type.map(str::trim).filter(|s| !s.is_empty())
    {
        params.insert("eeType".into(), serde_json::json!(et));
    }
    params.insert("jxl".into(), serde_json::json!(0));
    params.insert("chunkId".into(), serde_json::json!(chunk_id));
    serde_json::Value::Object(params)
}

#[allow(clippy::too_many_arguments)]
fn build_upload_chunk_params(
    clean_tid: &str,
    is_group: bool,
    total_chunks: usize,
    chunk_id: usize,
    file_name: &str,
    client_id: i64,
    total_size: u64,
    imei: &str,
    file_type: Option<&str>,
) -> serde_json::Value {
    let mut params = serde_json::Map::new();
    if is_group {
        params.insert("grid".into(), serde_json::json!(clean_tid));
    } else {
        params.insert("toid".into(), serde_json::json!(clean_tid));
    }
    params.insert("totalChunk".into(), serde_json::json!(total_chunks));
    params.insert("chunkId".into(), serde_json::json!(chunk_id));
    params.insert("fileName".into(), serde_json::json!(file_name));
    params.insert("clientId".into(), serde_json::json!(client_id));
    params.insert("totalSize".into(), serde_json::json!(total_size));
    params.insert("imei".into(), serde_json::json!(imei));
    if let Some(ft) = file_type.map(str::trim).filter(|s| !s.is_empty()) {
        params.insert("fileType".into(), serde_json::json!(ft));
    }
    serde_json::Value::Object(params)
}

fn build_send_link_params(
    options: &SendLinkOptions,
    parsed: &ParsedLink,
    thread_id: &str,
    thread_type: ThreadType,
    client_id: i64,
    imei: &str,
    lang: &str,
) -> Result<serde_json::Value> {
    let msg_text = match options.msg.as_deref().map(str::trim) {
        Some(m) if !m.is_empty() => {
            if m.contains(&options.link) {
                m.to_string()
            } else {
                format!("{m} {}", options.link)
            }
        }
        _ => options.link.clone(),
    };
    let href = if parsed.href.is_empty() {
        options.link.clone()
    } else {
        parsed.href.clone()
    };
    let title = if parsed.title.is_empty() {
        href.clone()
    } else {
        parsed.title.clone()
    };
    let link_type = if parsed.media.media_type > 0 {
        parsed.media.media_type
    } else {
        2
    };

    let mut params = serde_json::Map::new();
    params.insert("msg".into(), serde_json::json!(msg_text));
    params.insert("href".into(), serde_json::json!(href));
    params.insert("src".into(), serde_json::json!(parsed.src));
    params.insert("title".into(), serde_json::json!(title));
    params.insert("desc".into(), serde_json::json!(parsed.desc));
    params.insert("thumb".into(), serde_json::json!(parsed.thumb));
    params.insert("type".into(), serde_json::json!(link_type));
    params.insert(
        "media".into(),
        serde_json::json!(serde_json::to_string(&parsed.media)?),
    );
    params.insert("ttl".into(), serde_json::json!(options.ttl.unwrap_or(0)));
    params.insert("clientId".into(), serde_json::json!(client_id));

    match thread_type {
        ThreadType::Group => {
            params.insert("grid".into(), serde_json::json!(thread_id));
            params.insert("imei".into(), serde_json::json!(imei));
            params.insert("mentionInfo".into(), serde_json::json!(""));
        }
        ThreadType::User => {
            params.insert("toId".into(), serde_json::json!(thread_id));
            params.insert("imei".into(), serde_json::json!(imei));
            params.insert("language".into(), serde_json::json!(lang));
        }
    }
    apply_urgency(&mut params, options.urgency);
    Ok(serde_json::Value::Object(params))
}

fn build_send_photo_by_url_params(
    opts: &PhotoStickerSendOptions,
    thread_id: &str,
    thread_type: ThreadType,
    client_id: i64,
    imei: &str,
) -> Result<serde_json::Value> {
    let clean_tid = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
    if clean_tid.is_empty() || opts.ori_url.trim().is_empty() {
        return Err(ZaloError::InvalidArgument(
            "send_photo_by_url requires non-empty thread_id and ori_url".into(),
        ));
    }

    let is_group = thread_type == ThreadType::Group;
    let thumb_url = if opts.thumb_url.is_empty() {
        &opts.ori_url
    } else {
        &opts.thumb_url
    };
    let hd_url = if opts.hd_url.is_empty() {
        &opts.ori_url
    } else {
        &opts.hd_url
    };
    let properties = serde_json::to_string(&build_no_border_sticker_properties(
        opts.src_str.as_deref(),
        opts.src_type,
    ))?;

    let mut params = serde_json::Map::new();
    params.insert("clientId".into(), serde_json::json!(client_id));
    params.insert("title".into(), serde_json::json!(""));
    params.insert("oriUrl".into(), serde_json::json!(opts.ori_url));
    params.insert("thumbUrl".into(), serde_json::json!(thumb_url));
    params.insert("hdUrl".into(), serde_json::json!(hd_url));
    params.insert("width".into(), serde_json::json!(opts.width));
    params.insert("height".into(), serde_json::json!(opts.height));
    params.insert(
        "thumb_width".into(),
        serde_json::json!(opts.thumb_width.unwrap_or(opts.width)),
    );
    params.insert(
        "thumb_height".into(),
        serde_json::json!(opts.thumb_height.unwrap_or(opts.height)),
    );
    params.insert("properties".into(), serde_json::Value::String(properties));

    if let Some(ref content_id) = opts.content_id
        && !content_id.is_empty()
    {
        params.insert("contentId".into(), serde_json::json!(content_id));
    }
    if let Some(ref wurl) = opts.webp_url
        && !wurl.is_empty()
    {
        params.insert(
            "webp".into(),
            serde_json::Value::String(
                serde_json::json!({
                    "width": opts.width,
                    "height": opts.height,
                    "url": wurl,
                    "thumb": "",
                })
                .to_string(),
            ),
        );
    }
    if let Some(pst) = opts.p_sticker_type {
        params.insert(
            "jcp".into(),
            serde_json::Value::String(serde_json::json!({ "pStickerType": pst }).to_string()),
        );
    }

    params.insert("zsource".into(), serde_json::json!(-1));
    params.insert("ttl".into(), serde_json::json!(opts.ttl));

    if is_group {
        params.insert("grid".into(), serde_json::json!(clean_tid));
        params.insert("visibility".into(), serde_json::json!(0));
    } else {
        params.insert("toId".into(), serde_json::json!(clean_tid));
        params.insert("imei".into(), serde_json::json!(imei));
    }

    if let Some(ref q) = opts.quote {
        apply_quote(&mut params, q, is_group)?;
    }
    apply_urgency(&mut params, opts.urgency);

    Ok(serde_json::Value::Object(params))
}

fn receipt_item_json(self_uid: &str, msg: &ReceiptMessageParam, is_group: bool) -> serde_json::Value {
    let di = if is_group {
        msg.id_to.trim_start_matches('g')
    } else if msg.id_to == self_uid {
        "0"
    } else {
        msg.id_to.as_str()
    };
    serde_json::json!({
        "cmi": msg.cli_msg_id,
        "gmi": msg.msg_id,
        "si": msg.uid_from,
        "di": di,
        "mt": msg.msg_type,
        "st": msg.st,
        "at": msg.at,
        "cmd": msg.cmd,
        "ts": msg.ts,
    })
}

fn is_transient_upload_err(err: &ZaloError) -> bool {
    match err {
        ZaloError::Http(_) => true,
        ZaloError::Api {
            code: Some(code), ..
        } => (500..=599).contains(code),
        _ => false,
    }
}

async fn post_chunk_with_retry<T, F, Fut>(
    cancel: Option<&UploadCancelFlag>,
    mut make_req: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let mut attempt = 0usize;
    loop {
        check_upload_cancelled(cancel)?;
        match make_req().await {
            Ok(res) => return Ok(res),
            Err(err)
                if is_transient_upload_err(&err)
                    && attempt < UPLOAD_CHUNK_RETRY_DELAYS_MS.len() =>
            {
                let delay_ms = UPLOAD_CHUNK_RETRY_DELAYS_MS[attempt];
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                check_upload_cancelled(cancel)?;
            }
            Err(err) => return Err(err),
        }
    }
}

fn parse_json_if_str(val: serde_json::Value) -> Result<serde_json::Value> {
    match val {
        serde_json::Value::String(ref s) if !s.trim().is_empty() => {
            Ok(serde_json::from_str::<serde_json::Value>(s.trim())?)
        }
        other => Ok(other),
    }
}

fn unwrap_status_infos_entries(val: &serde_json::Value) -> Result<Option<Vec<serde_json::Value>>> {
    let parsed = parse_json_if_str(val.clone())?;
    if let Some(arr) = parsed.as_array() {
        return Ok(Some(arr.clone()));
    }
    if let Some(inner_data) = parsed.get("data") {
        let inner = parse_json_if_str(inner_data.clone())?;
        if let Some(arr) = inner.as_array() {
            return Ok(Some(arr.clone()));
        }
    }
    Ok(None)
}

fn parse_message_status_response(val: serde_json::Value) -> Result<Vec<MessageDeliveryStatus>> {
    let parsed = parse_json_if_str(val)?;
    let data_val = match parsed.get("data") {
        Some(v) => parse_json_if_str(v.clone())?,
        None => parsed.clone(),
    };
    let entries = if let Some(si) = data_val.get("statusInfos") {
        unwrap_status_infos_entries(si)?
    } else if let Some(si) = parsed.get("statusInfos") {
        unwrap_status_infos_entries(si)?
    } else {
        data_val.as_array().cloned()
    };
    let Some(entries) = entries else {
        return Ok(Vec::new());
    };
    let mut statuses = Vec::new();
    for entry in entries {
        if let Some(ids) = entry.get("ids").and_then(|v| v.as_array()) {
            for item in ids {
                if let Ok(parsed_item) = serde_json::from_value::<MessageDeliveryStatus>(item.clone())
                {
                    statuses.push(parsed_item);
                }
            }
        }
    }
    Ok(statuses)
}

fn parse_important_messages_response(
    self_uid: &str,
    val: serde_json::Value,
) -> Result<ImportantMessagesPage> {
    let parsed = match val {
        serde_json::Value::String(ref s) if !s.trim().is_empty() => {
            serde_json::from_str::<serde_json::Value>(s.trim())?
        }
        other => other,
    };
    let msg_root = match parsed.get("message") {
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
            serde_json::from_str::<serde_json::Value>(s.trim())?
        }
        Some(v) if v.is_object() => v.clone(),
        _ => parsed,
    };
    let more = msg_root.get("more").is_some_and(value_is_truthy);
    let raw_msgs = msg_root
        .get("msgs")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let raw_group_msgs = msg_root
        .get("groupMsgs")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let (msgs, mut undos, mut deletes) =
        split_raw_messages(self_uid, raw_msgs, ThreadType::User, "fetchImportant.msgs");
    let (group_msgs, group_undos, group_deletes) = split_raw_messages(
        self_uid,
        raw_group_msgs,
        ThreadType::Group,
        "fetchImportant.groupMsgs",
    );
    undos.extend(group_undos);
    deletes.extend(group_deletes);
    Ok(ImportantMessagesPage {
        more,
        msgs,
        group_msgs,
        undos,
        deletes,
    })
}

fn build_forward_wire_fields(
    input: &ForwardMessageInput,
) -> Result<(String, Option<String>, Option<String>)> {
    let mut msg_info_map = input
        .msg_info
        .as_object()
        .cloned()
        .ok_or_else(|| ZaloError::InvalidArgument("Forward msg_info must be an object".into()))?;

    let mut decor_log_str = None;
    if let Some(ref r) = input.reference {
        let ref_wrapper = serde_json::json!({
            "type": 3,
            "data": serde_json::to_string(r)?,
        });
        msg_info_map.insert("reference".into(), serde_json::json!(ref_wrapper.to_string()));
        decor_log_str = Some(
            serde_json::json!({
                "fw": {
                    "pmsg": { "st": 1, "ts": r.ts, "id": r.id },
                    "rmsg": { "st": 1, "ts": r.ts, "id": r.id },
                    "fwLvl": r.fw_lvl,
                }
            })
            .to_string(),
        );
    }

    let ext_msg_prop = if (input.msg_type == forward_msg_type::PHOTO
        || input.msg_type == forward_msg_type::VIDEO)
        && let Some(layout_id) = msg_info_map.get("groupLayoutId")
    {
        Some(
            serde_json::json!({
                "groupMediaMsg": {
                    "groupLayoutId": layout_id,
                }
            })
            .to_string(),
        )
    } else {
        None
    };

    let msg_info_str = serde_json::Value::Object(msg_info_map).to_string();
    Ok((msg_info_str, decor_log_str, ext_msg_prop))
}

fn split_raw_messages_with_oa(
    self_uid: &str,
    items: &[serde_json::Value],
    thread_type: ThreadType,
    oa_thread_id: Option<&str>,
    context: &str,
) -> (Vec<ZaloMessage>, Vec<UndoEvent>, Vec<DeleteMessageEvent>) {
    let (mut messages, mut undos, mut deletes) =
        split_raw_messages(self_uid, items, thread_type, context);
    if let Some(oa_id) = oa_thread_id {
        for msg in &mut messages {
            msg.thread_id = oa_id.to_string();
        }
        for undo in &mut undos {
            undo.thread_id = oa_id.to_string();
        }
        for del in &mut deletes {
            del.thread_id = oa_id.to_string();
        }
    }
    (messages, undos, deletes)
}

fn parse_status_response(val: serde_json::Value) -> Result<StatusResponse> {
    if val.is_null() {
        return Ok(StatusResponse::default());
    }
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
            return Ok(StatusResponse::default());
        }
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if parsed.is_null() {
                return Ok(StatusResponse::default());
            }
            return Ok(serde_json::from_value(parsed)?);
        }
        return Ok(StatusResponse::default());
    }
    Ok(serde_json::from_value(val)?)
}

#[derive(Debug, Deserialize)]
struct RawUploadResp {
    #[serde(default)]
    finished: serde_json::Value,
    #[serde(rename = "clientFileId", default, deserialize_with = "de_i64_from_any")]
    client_file_id: i64,
    #[serde(rename = "chunkId", default, deserialize_with = "de_i32_from_any")]
    chunk_id: i32,
    #[serde(rename = "fileId", default)]
    file_id: Option<serde_json::Value>,
    #[serde(rename = "photoId", default)]
    photo_id: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "de_opt_string_from_any")]
    url: Option<String>,
    #[serde(rename = "normalUrl", default, deserialize_with = "de_opt_string_from_any")]
    normal_url: Option<String>,
    #[serde(rename = "oriUrl", default, deserialize_with = "de_opt_string_from_any")]
    ori_url: Option<String>,
    #[serde(rename = "hdUrl", default, deserialize_with = "de_opt_string_from_any")]
    hd_url: Option<String>,
    #[serde(rename = "thumbUrl", default, deserialize_with = "de_opt_string_from_any")]
    thumb_url: Option<String>,
}

fn extract_uploaded_url(val: &serde_json::Value) -> Option<String> {
    for key in [
        "url",
        "fileUrl",
        "oriUrl",
        "hdUrl",
        "normalUrl",
        "thumbUrl",
    ] {
        if let Some(s) = val.get(key).and_then(|v| v.as_str()) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn build_minimal_png() -> Result<Vec<u8>> {
    fn crc32_ieee(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let crc = crc32_ieee(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&[0, 0, 0, 0, 0])?;
    let idat = encoder.finish()?;

    let mut png = Vec::with_capacity(64 + idat.len());
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    // 1x1 8-bit RGBA IHDR
    push_chunk(&mut png, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
    push_chunk(&mut png, b"IDAT", &idat);
    push_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

fn nretry_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("nretry", HeaderValue::from_static("0"));
    headers
}

fn is_ascii_numeric_msg_id(raw: &str) -> bool {
    let t = raw.trim();
    !t.is_empty() && t != "0" && t.bytes().all(|b| b.is_ascii_digit())
}

fn effective_cloud_msg_src(src: i32) -> i32 {
    if src == 0 { CLOUD_MSG_SRC_UNKNOWN } else { src }
}

fn build_cloud_message_params(
    clean_gid: &str,
    last_msg_id: Option<&str>,
    options: &GetCloudMessageOptions,
    imei: &str,
) -> serde_json::Value {
    let cursor_id = last_msg_id
        .map(str::trim)
        .filter(|s| is_ascii_numeric_msg_id(s))
        .unwrap_or("0");
    let clean_local_ids: Vec<&str> = options
        .local_msg_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| is_ascii_numeric_msg_id(s))
        .collect();

    let mut params = serde_json::Map::new();
    params.insert("groupId".into(), serde_json::json!(clean_gid));
    params.insert("globalMsgId".into(), serde_json::json!(cursor_id));
    params.insert("count".into(), serde_json::json!(50));
    params.insert("msgIds".into(), serde_json::json!(clean_local_ids));
    params.insert("imei".into(), serde_json::json!(imei));
    if options.is_oa {
        params.insert("isOA".into(), serde_json::json!(1));
    }
    params.insert(
        "src".into(),
        serde_json::json!(effective_cloud_msg_src(options.src)),
    );
    serde_json::Value::Object(params)
}

fn build_cloud_message_jump_params(
    clean_gid: &str,
    global_msg_id: &str,
    count: u32,
    is_oa: bool,
) -> serde_json::Value {
    let mut params = serde_json::Map::new();
    params.insert("groupId".into(), serde_json::json!(clean_gid));
    params.insert("globalMsgId".into(), serde_json::json!(global_msg_id));
    params.insert(
        "count".into(),
        serde_json::json!(if count == 0 { 50 } else { count }),
    );
    params.insert("msgJump".into(), serde_json::json!(1));
    params.insert("msgIds".into(), serde_json::json!([]));
    if is_oa {
        params.insert("isOA".into(), serde_json::json!(1));
    }
    params.insert("src".into(), serde_json::json!(-1));
    serde_json::Value::Object(params)
}

fn detect_voice_file_type(filename: &str, audio_bytes: &[u8]) -> &'static str {
    if audio_bytes.starts_with(b"#!AMR") || file_extension(filename) == "amr" {
        "amr"
    } else if (audio_bytes.len() >= 12
        && &audio_bytes[0..4] == b"RIFF"
        && &audio_bytes[8..12] == b"WAVE")
        || file_extension(filename) == "wav"
    {
        "wav"
    } else {
        "aac"
    }
}

fn build_voice_forward_msg_info(voice_url: &str, duration_ms: Option<i64>) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("m4aUrl".into(), serde_json::json!(voice_url));
    map.insert("voiceUrl".into(), serde_json::json!(voice_url));
    if let Some(dur) = duration_ms.filter(|&d| d > 0) {
        map.insert("duration".into(), serde_json::json!(dur));
    }
    serde_json::Value::Object(map)
}

fn parse_json_flag_i32(val: Option<&serde_json::Value>) -> i32 {
    match val {
        Some(serde_json::Value::Number(n)) => i32::from(n.as_i64().unwrap_or(0) != 0),
        Some(serde_json::Value::Bool(b)) => i32::from(*b),
        Some(serde_json::Value::String(s)) => {
            let clean = s.trim();
            i32::from(clean == "1" || clean.eq_ignore_ascii_case("true"))
        }
        _ => 0,
    }
}

fn parse_cloud_message_response(
    self_uid: &str,
    clean_gid: &str,
    is_oa: bool,
    mut val: serde_json::Value,
) -> Result<GetCloudMessageResponse> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(GetCloudMessageResponse::default());
        }
        val = serde_json::from_str(trimmed)?;
    }
    if val.is_null() {
        return Ok(GetCloudMessageResponse::default());
    }

    let raw_error = val
        .get("error")
        .or_else(|| val.get("error_code"))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
        .unwrap_or(0) as i32;

    let raw_items = ["groupMsgs", "msgs", "pageMsgs"]
        .into_iter()
        .find_map(|key| {
            val.get(key)
                .and_then(|v| v.as_array())
                .filter(|arr| !arr.is_empty())
                .map(Vec::as_slice)
        })
        .unwrap_or(&[]);

    if raw_error == 10002 && raw_items.is_empty() {
        return Ok(GetCloudMessageResponse::default());
    }

    let error = if raw_error == 10002 { 0 } else { raw_error };
    if error != 0 {
        tracing::warn!(
            group_id = clean_gid,
            error,
            is_oa,
            "get_cloud_message returned non-zero error status"
        );
    }

    let thread_type = if is_oa {
        ThreadType::User
    } else {
        ThreadType::Group
    };
    let oa_id = is_oa.then_some(clean_gid);
    let (messages, undos, deletes) =
        split_raw_messages_with_oa(self_uid, raw_items, thread_type, oa_id, "cloud_msg");

    Ok(GetCloudMessageResponse {
        error,
        messages,
        undos,
        deletes,
        last_msg_id: json_str_field(&val, "lastMsgId"),
        min_msg_id: json_str_field(&val, "minMsgId"),
        max_msg_id: json_str_field(&val, "maxMsgId"),
        msg_jump_id: json_str_field(&val, "msgJumpId"),
        has_more: if raw_error == 10002 {
            0
        } else {
            parse_json_flag_i32(val.get("hasMore"))
        },
        is_old: parse_json_flag_i32(val.get("isOld")),
        is_filtered: val.get("isFiltered").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
        is_filtered_by_phase: val
            .get("isFilteredByPhase")
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32,
        is_filtered_by_time_join: val
            .get("isFilteredByTimeJoin")
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32,
        root_msg_id: val
            .get("rootMsgId")
            .and_then(|v| if v.is_null() { None } else { v.as_str().map(str::to_string) }),
        is_root_del: val.get("isRootDel").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
        ts_join_group: val.get("tsJoinGroup").and_then(|v| v.as_i64()),
    })
}

fn parse_cloud_batch_messages(
    self_uid: &str,
    mut val: serde_json::Value,
) -> Result<CloudBatchMessagesResponse> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(CloudBatchMessagesResponse::default());
        }
        val = serde_json::from_str(trimmed)?;
    }
    if val.is_null() {
        return Ok(CloudBatchMessagesResponse::default());
    }
    if let Some(inner) = val.get("data").cloned()
        && !inner.is_null()
    {
        val = match inner {
            serde_json::Value::String(s) if !s.trim().is_empty() => serde_json::from_str(&s)?,
            other => other,
        };
    }

    let mut groups: HashMap<String, Vec<ZaloMessage>> = HashMap::new();
    let mut undos: HashMap<String, Vec<UndoEvent>> = HashMap::new();

    if let Some(items) = val
        .get("groupMsgs")
        .or_else(|| val.get("msgs"))
        .and_then(|v| v.as_array())
    {
        let (msgs, u_evs, _) =
            split_raw_messages_with_oa(self_uid, items, ThreadType::Group, None, "cloud_batch");
        for m in msgs {
            groups.entry(m.thread_id.clone()).or_default().push(m);
        }
        for u in u_evs {
            undos.entry(u.thread_id.clone()).or_default().push(u);
        }
        return Ok(CloudBatchMessagesResponse { groups, undos });
    }

    if let Some(map) = val.as_object() {
        for (raw_gid, entry) in map {
            let gid = raw_gid.strip_prefix('g').unwrap_or(raw_gid).to_string();
            let items_opt = entry
                .as_array()
                .or_else(|| entry.get("groupMsgs").and_then(|v| v.as_array()))
                .or_else(|| entry.get("msgs").and_then(|v| v.as_array()));
            let Some(items) = items_opt else {
                continue;
            };
            let (msgs, u_evs, _) =
                split_raw_messages_with_oa(self_uid, items, ThreadType::Group, None, "cloud_batch");
            if !msgs.is_empty() {
                groups.insert(gid.clone(), msgs);
            }
            if !u_evs.is_empty() {
                undos.insert(gid, u_evs);
            }
        }
        return Ok(CloudBatchMessagesResponse { groups, undos });
    }

    if let Some(arr) = val.as_array() {
        for entry in arr {
            let items = entry
                .get("groupMsgs")
                .or_else(|| entry.get("msgs"))
                .and_then(|v| v.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let (msgs, u_evs, _) =
                split_raw_messages_with_oa(self_uid, items, ThreadType::Group, None, "cloud_batch");
            let explicit_gid = entry
                .get("groupId")
                .or_else(|| entry.get("grid"))
                .and_then(|v| v.as_str())
                .map(|s| s.strip_prefix('g').unwrap_or(s).to_string());
            if let Some(gid) = explicit_gid {
                if !msgs.is_empty() {
                    groups.entry(gid.clone()).or_default().extend(msgs);
                }
                if !u_evs.is_empty() {
                    undos.entry(gid).or_default().extend(u_evs);
                }
            } else {
                for m in msgs {
                    groups.entry(m.thread_id.clone()).or_default().push(m);
                }
                for u in u_evs {
                    undos.entry(u.thread_id.clone()).or_default().push(u);
                }
            }
        }
    }

    Ok(CloudBatchMessagesResponse { groups, undos })
}

fn build_mentions_json(
    thread_type: ThreadType,
    msg: &str,
    mentions: &[OutgoingMention],
) -> Result<Vec<serde_json::Value>> {
    if thread_type != ThreadType::Group || mentions.is_empty() {
        return Ok(Vec::new());
    }
    let msg_utf16_len = msg.encode_utf16().count();
    let mut total_len = 0usize;
    let mut out = Vec::new();
    for m in mentions {
        if !m.uid.is_empty() && m.len > 0 {
            total_len = total_len.saturating_add(m.len);
            out.push(serde_json::json!({
                "pos": m.pos,
                "uid": m.uid,
                "len": m.len,
                "type": if m.uid == "-1" { 1 } else { 0 },
            }));
        }
    }
    if total_len > msg_utf16_len {
        return Err(ZaloError::InvalidArgument(
            "Invalid mentions: total mention length exceeds message length".into(),
        ));
    }
    Ok(out)
}

fn apply_urgency(
    params: &mut serde_json::Map<String, serde_json::Value>,
    urgency: Option<Urgency>,
) {
    if let Some(u) = urgency
        && matches!(u, Urgency::Important | Urgency::Urgent)
    {
        params.insert("metaData".into(), serde_json::json!({ "urgency": u as u8 }));
    }
}

fn prepare_qmsg(quote: &SendMessageQuote) -> String {
    if quote.msg_type == "chat.todo"
        && let Some(params_str) = quote.content.get("params").and_then(|v| v.as_str())
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(params_str)
        && let Some(content) = parsed
            .get("item")
            .and_then(|i| i.get("content"))
            .and_then(|c| c.as_str())
    {
        return content.to_string();
    }
    String::new()
}

fn prepare_qmsg_attach(quote: &SendMessageQuote) -> Option<serde_json::Value> {
    if quote.content.is_string() {
        return quote.property_ext.clone();
    }
    if quote.msg_type == "chat.todo" {
        return Some(serde_json::json!({
            "properties": {
                "color": 0,
                "size": 0,
                "type": 0,
                "subType": 0,
                "ext": "{\"shouldParseLinkOrContact\":0}",
            }
        }));
    }
    if let Some(obj) = quote.content.as_object() {
        let mut out = obj.clone();
        if let Some(thumb) = obj.get("thumb").cloned() {
            out.insert("thumbUrl".into(), thumb);
        }
        if let Some(href) = obj.get("href").cloned() {
            out.insert("oriUrl".into(), href.clone());
            out.insert("normalUrl".into(), href);
        }
        return Some(serde_json::Value::Object(out));
    }
    None
}

fn attachment_extension(input: &AttachmentInput) -> String {
    match input {
        AttachmentInput::Path { path, .. } => path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase(),
        AttachmentInput::Bytes { filename, .. } => file_extension(filename),
    }
}

fn file_extension(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_video_extension(ext: &str) -> bool {
    matches!(ext, "mp4" | "mov" | "mkv" | "webm")
}

async fn attachment_byte_len(input: &AttachmentInput) -> Result<u64> {
    match input {
        AttachmentInput::Path { path, .. } => Ok(tokio::fs::metadata(path).await?.len()),
        AttachmentInput::Bytes { data, .. } => Ok(data.len() as u64),
    }
}

async fn prepare_attachment_stream(
    input: &AttachmentInput,
    max_size_mb: Option<(i64, &str)>,
) -> Result<(String, u64, Option<u32>, Option<u32>)> {
    let (file_name, byte_len, width, height) = match input {
        AttachmentInput::Path {
            path,
            width,
            height,
        } => {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| ZaloError::InvalidArgument("Invalid attachment file path".into()))?
                .to_string();
            let meta_len = tokio::fs::metadata(path).await?.len();
            (file_name, meta_len, *width, *height)
        }
        AttachmentInput::Bytes {
            data,
            filename,
            width,
            height,
        } => {
            if filename.trim().is_empty() {
                return Err(ZaloError::InvalidArgument("Missing filename".into()));
            }
            (filename.clone(), data.len() as u64, *width, *height)
        }
    };

    if let Some((limit_mb, kind_label)) = max_size_mb
        && limit_mb > 0
    {
        let limit_bytes = (limit_mb as u64).saturating_mul(1024 * 1024);
        if byte_len > limit_bytes {
            return Err(ZaloError::InvalidArgument(format!(
                "{kind_label} {file_name} exceeds maximum size of {limit_mb} MB"
            )));
        }
    }

    Ok((file_name, byte_len, width, height))
}

async fn detect_attachment_image_dimensions(input: &AttachmentInput) -> Option<(u32, u32)> {
    const HEADER_READ_LIMIT: usize = 64 * 1024;
    match input {
        AttachmentInput::Bytes { data, .. } => {
            detect_image_dimensions(&data[..data.len().min(HEADER_READ_LIMIT)])
        }
        AttachmentInput::Path { path, .. } => {
            let mut file = tokio::fs::File::open(path).await.ok()?;
            let mut buf = vec![0u8; HEADER_READ_LIMIT];
            let mut filled = 0usize;
            while filled < HEADER_READ_LIMIT {
                let n = file.read(&mut buf[filled..]).await.ok()?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            detect_image_dimensions(&buf[..filled])
        }
    }
}

async fn read_file_chunk(file: &mut tokio::fs::File, expected_len: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; expected_len];
    let mut filled = 0usize;
    while filled < expected_len {
        let n = file.read(&mut buf[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
}

async fn read_attachment_bytes(
    input: &AttachmentInput,
    max_size_mb: Option<(i64, &str)>,
) -> Result<(String, Vec<u8>, Option<u32>, Option<u32>)> {
    let (file_name, byte_len) = match input {
        AttachmentInput::Path { path, .. } => {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| ZaloError::InvalidArgument("Invalid attachment file path".into()))?
                .to_string();
            let meta_len = tokio::fs::metadata(path).await?.len();
            (file_name, meta_len)
        }
        AttachmentInput::Bytes { data, filename, .. } => {
            if filename.trim().is_empty() {
                return Err(ZaloError::InvalidArgument("Missing filename".into()));
            }
            (filename.clone(), data.len() as u64)
        }
    };

    if let Some((limit_mb, kind_label)) = max_size_mb
        && limit_mb > 0
    {
        let limit_bytes = (limit_mb as u64).saturating_mul(1024 * 1024);
        if byte_len > limit_bytes {
            return Err(ZaloError::InvalidArgument(format!(
                "{kind_label} {file_name} exceeds maximum size of {limit_mb} MB"
            )));
        }
    }

    match input {
        AttachmentInput::Path {
            path,
            width,
            height,
        } => {
            if byte_len == 0 {
                return Ok((file_name, Vec::new(), *width, *height));
            }
            let bytes = tokio::fs::read(path).await?;
            Ok((file_name, bytes, *width, *height))
        }
        AttachmentInput::Bytes {
            data,
            width,
            height,
            ..
        } => Ok((file_name, data.clone(), *width, *height)),
    }
}

fn value_opt_to_string(val: Option<&serde_json::Value>) -> Option<String> {
    match val {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn json_str_field(v: &serde_json::Value, key: &str) -> String {
    match v.get(key) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Pure-Rust PNG/GIF/JPEG/WebP header parser to avoid forcing callers to provide dimensions.
pub fn detect_image_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8-byte signature + IHDR length/type + width (4 BE) + height (4 BE)
    if data.len() >= 24 && &data[0..8] == b"\x89PNG\r\n\x1a\n" && &data[12..16] == b"IHDR" {
        let w = u32::from_be_bytes(data[16..20].try_into().ok()?);
        let h = u32::from_be_bytes(data[20..24].try_into().ok()?);
        return Some((w, h));
    }

    // GIF: GIF87a / GIF89a + width (2 LE) + height (2 LE)
    if data.len() >= 10 && (&data[0..6] == b"GIF87a" || &data[0..6] == b"GIF89a") {
        let w = u32::from(u16::from_le_bytes([data[6], data[7]]));
        let h = u32::from(u16::from_le_bytes([data[8], data[9]]));
        return Some((w, h));
    }

    // WebP: RIFF....WEBP
    if data.len() >= 30 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        if &data[12..16] == b"VP8X" {
            let w = 1 + u32::from_le_bytes([data[24], data[25], data[26], 0]);
            let h = 1 + u32::from_le_bytes([data[27], data[28], data[29], 0]);
            return Some((w, h));
        }
        if &data[12..16] == b"VP8 " && data.len() >= 30 {
            let w = u32::from(u16::from_le_bytes([data[26], data[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([data[28], data[29]]) & 0x3FFF);
            return Some((w, h));
        }
        if &data[12..16] == b"VP8L" && data.len() >= 25 {
            let bits = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            return Some((w, h));
        }
    }

    // JPEG: scan SOF0..SOF3 / SOF5..SOF7 / SOF9..SOF11 / SOF13..SOF15
    if data.len() >= 4 && data[0] == 0xFF && data[1] == 0xD8 {
        let mut i = 2usize;
        while i + 3 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < data.len() && data[i] == 0xFF {
                i += 1;
            }
            if i >= data.len() {
                break;
            }
            let marker = data[i];
            i += 1;
            if marker == 0xD8 || marker == 0xD9 || marker == 0x00 || (0xD0..=0xD7).contains(&marker)
            {
                continue;
            }
            if i + 1 >= data.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > data.len() {
                break;
            }
            let is_sof = matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            );
            if is_sof && seg_len >= 7 {
                let h = u32::from(u16::from_be_bytes([data[i + 3], data[i + 4]]));
                let w = u32::from(u16::from_be_bytes([data[i + 5], data[i + 6]]));
                return Some((w, h));
            }
            i += seg_len;
        }
    }

    // BMP: "BM" + DIB header (12-byte OS/2 or >=40-byte Windows)
    if data.len() >= 26 && &data[0..2] == b"BM" {
        let dib_size = u32::from_le_bytes(data[14..18].try_into().ok()?);
        if dib_size == 12 {
            let w = u32::from(u16::from_le_bytes([data[18], data[19]]));
            let h = u32::from(u16::from_le_bytes([data[20], data[21]]));
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        } else if dib_size >= 40 {
            let w = i32::from_le_bytes(data[18..22].try_into().ok()?);
            let h = i32::from_le_bytes(data[22..26].try_into().ok()?);
            if w > 0 && h != 0 {
                return Some((w as u32, h.unsigned_abs()));
            }
        }
    }

    None
}

fn build_reactions_batch_params(
    thread_id: &str,
    thread_type: ThreadType,
    items: &[ReactionBatchEntry],
    imei: &str,
    base_client_id: i64,
) -> Result<serde_json::Value> {
    if items.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing reaction items for add_reactions_batch".into(),
        ));
    }
    let clean_id = match thread_type {
        ThreadType::Group => thread_id.strip_prefix('g').unwrap_or(thread_id).trim(),
        ThreadType::User => thread_id.trim(),
    };
    if clean_id.is_empty() {
        return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
    }

    let mut react_list = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let g_msg_id: i64 = item.msg_id.parse().map_err(|_| {
            ZaloError::InvalidArgument(format!("Invalid numeric msg_id: {}", item.msg_id))
        })?;
        let c_msg_id: i64 = item.cli_msg_id.parse().map_err(|_| {
            ZaloError::InvalidArgument(format!("Invalid numeric cli_msg_id: {}", item.cli_msg_id))
        })?;
        let (r_icon, r_type, source) = item.reaction.wire_spec();
        let inner_msg = serde_json::json!({
            "rMsg": [{
                "gMsgID": g_msg_id,
                "cMsgID": c_msg_id,
                "msgType": item.msg_type,
            }],
            "rIcon": r_icon,
            "rType": r_type,
            "source": source,
        });
        let client_id = item
            .client_id
            .unwrap_or_else(|| base_client_id.saturating_add(idx as i64));
        react_list.push(serde_json::json!({
            "message": inner_msg.to_string(),
            "clientId": client_id,
        }));
    }

    let mut params = serde_json::Map::new();
    params.insert("react_list".into(), serde_json::Value::Array(react_list));
    match thread_type {
        ThreadType::User => {
            params.insert("toid".into(), serde_json::json!(clean_id));
        }
        ThreadType::Group => {
            params.insert("grid".into(), serde_json::json!(clean_id));
            params.insert("imei".into(), serde_json::json!(imei));
        }
    }
    Ok(serde_json::Value::Object(params))
}

fn clean_non_empty_msg_ids(msg_ids: &[&str], op_name: &str) -> Result<Vec<String>> {
    let cleaned: Vec<String> = msg_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if cleaned.is_empty() {
        return Err(ZaloError::InvalidArgument(format!(
            "Missing msg_ids for {op_name}"
        )));
    }
    Ok(cleaned)
}

fn build_react_delivered_params(
    thread_id: &str,
    thread_type: ThreadType,
    msg_ids: &[&str],
    imei: &str,
) -> Result<serde_json::Value> {
    let cleaned = clean_non_empty_msg_ids(msg_ids, "send_react_delivered")?;
    let mut map = serde_json::Map::new();
    if thread_type == ThreadType::Group {
        let clean_gid = thread_id.strip_prefix('g').unwrap_or(thread_id).trim();
        if clean_gid.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing thread_id for group react_delivered".into(),
            ));
        }
        map.insert("grid".into(), serde_json::json!(clean_gid));
    }
    map.insert("msg_ids".into(), serde_json::json!(cleaned));
    map.insert("imei".into(), serde_json::json!(imei));
    Ok(serde_json::Value::Object(map))
}

fn build_react_seen_params(
    thread_id: &str,
    thread_type: ThreadType,
    msg_ids: &[&str],
    imei: &str,
) -> Result<serde_json::Value> {
    let clean_id = match thread_type {
        ThreadType::Group => thread_id.strip_prefix('g').unwrap_or(thread_id).trim(),
        ThreadType::User => thread_id.trim(),
    };
    if clean_id.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing thread_id for send_react_seen".into(),
        ));
    }
    let cleaned = clean_non_empty_msg_ids(msg_ids, "send_react_seen")?;
    let mut info = serde_json::Map::new();
    info.insert("msgIds".into(), serde_json::json!(cleaned));
    match thread_type {
        ThreadType::User => info.insert("uid".into(), serde_json::json!(clean_id)),
        ThreadType::Group => info.insert("groupId".into(), serde_json::json!(clean_id)),
    };
    Ok(serde_json::json!({
        "seenInfos": [serde_json::Value::Object(info)],
        "imei": imei,
    }))
}

fn build_quick_message_upload_chunk_params(
    file_name: &str,
    toid: &str,
    client_id: i64,
    total_size: u64,
    total_chunks: usize,
    chunk_id: usize,
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "totalChunk": total_chunks,
        "fileName": file_name,
        "clientId": client_id,
        "totalSize": total_size,
        "imei": imei,
        "chunkId": chunk_id,
        "toid": toid,
        "featureId": 1,
    })
}

fn value_is_truthy(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        }
        _ => false,
    }
}

fn parse_scan_url_is_safe(val: &serde_json::Value) -> bool {
    let parsed_str = val
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
    let root = parsed_str.as_ref().unwrap_or(val);
    let inner = root.get("data").filter(|v| v.is_object()).unwrap_or(root);
    inner
        .get("isSafe")
        .or_else(|| inner.get("is_safe"))
        .is_some_and(value_is_truthy)
}

fn build_renew_media_link_params(
    clean_to: &str,
    thread_type: ThreadType,
    is_cloud: bool,
    msg_type: &str,
    content_json: &str,
    client_id: i64,
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "toId": clean_to,
        "msgType": msg_type,
        "msgInfo": content_json,
        "clientId": client_id,
        "imei": imei,
        "isGroup": if thread_type == ThreadType::Group || is_cloud { 1 } else { 0 },
    })
}

fn build_translate_message_params(
    req_id: &str,
    clean_thread: &str,
    thread_type: ThreadType,
    src_lang: &str,
    des_lang: &str,
    text: &str,
) -> serde_json::Value {
    serde_json::json!({
        "reqId": req_id,
        "threadId": clean_thread,
        "type": if thread_type == ThreadType::Group { 1 } else { 0 },
        "srcLang": src_lang,
        "desLang": des_lang,
        "msg": {
            "text": text,
            "metadata": {
                "immutableItems": [],
            }
        }
    })
}

fn parse_translate_response(val: &serde_json::Value) -> Result<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
            return parse_translate_response(&parsed);
        }
    }
    let root = val.get("data").filter(|v| v.is_object()).unwrap_or(val);
    if let Some(text) = root.get("text").and_then(|v| v.as_str()) {
        return Ok(text.to_string());
    }
    if let Some(text) = root
        .get("msg")
        .and_then(|m| m.get("text"))
        .and_then(|v| v.as_str())
    {
        return Ok(text.to_string());
    }
    Err(ZaloError::api(
        None,
        "Missing translated text in AI translate response",
    ))
}

fn build_update_translate_setting_params(
    clean_thread: &str,
    setting: &TranslateSetting,
) -> Result<serde_json::Value> {
    let src = setting.src_lang.trim();
    let dst = setting.des_lang.trim();
    if src.is_empty() != dst.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "src_lang and des_lang must both be provided or both empty".into(),
        ));
    }
    if !src.is_empty() && src == dst {
        return Err(ZaloError::InvalidArgument(
            "src_lang and des_lang must differ".into(),
        ));
    }
    let mut inner = serde_json::Map::new();
    inner.insert(
        "auto".into(),
        serde_json::json!(if setting.auto_enabled { 1 } else { 0 }),
    );
    if !src.is_empty() {
        inner.insert("srcLang".into(), serde_json::json!(src));
        inner.insert("desLang".into(), serde_json::json!(dst));
    }
    Ok(serde_json::json!({
        "threadId": clean_thread,
        "type": setting.thread_type,
        "settings": serde_json::Value::Object(inner),
    }))
}

fn json_scalar_str(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::String(s) => s.trim().to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn json_flag_bool(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        }
        _ => false,
    }
}

fn parse_translate_setting_entry(
    entry: &serde_json::Value,
    default_thread: &str,
    default_type: i32,
) -> TranslateSetting {
    let settings_obj = entry.get("settings").filter(|v| v.is_object()).unwrap_or(entry);
    let raw_tid = entry
        .get("threadId")
        .or_else(|| entry.get("thread_id"))
        .map(json_scalar_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_thread.to_string());
    let thread_id = raw_tid.strip_prefix('g').unwrap_or(&raw_tid).to_string();
    let thread_type = entry
        .get("type")
        .or_else(|| entry.get("thread_type"))
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
        .and_then(|n| i32::try_from(n).ok())
        .unwrap_or(default_type);
    let auto_enabled = settings_obj
        .get("auto")
        .or_else(|| settings_obj.get("auto_enabled"))
        .is_some_and(json_flag_bool);
    let src_lang = settings_obj
        .get("srcLang")
        .or_else(|| settings_obj.get("src_lang"))
        .map(json_scalar_str)
        .unwrap_or_default();
    let des_lang = settings_obj
        .get("desLang")
        .or_else(|| settings_obj.get("des_lang"))
        .map(json_scalar_str)
        .unwrap_or_default();
    TranslateSetting {
        thread_id,
        thread_type,
        auto_enabled,
        src_lang,
        des_lang,
    }
}

fn parse_translate_setting_response(
    val: &serde_json::Value,
    clean_thread: &str,
    thread_type: ThreadType,
) -> Result<TranslateSetting> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
            let t = if thread_type == ThreadType::Group { 1 } else { 0 };
            return Ok(TranslateSetting {
                thread_id: clean_thread.to_string(),
                thread_type: t,
                auto_enabled: false,
                src_lang: String::new(),
                des_lang: String::new(),
            });
        }
        let parsed: serde_json::Value = serde_json::from_str(trimmed)?;
        return parse_translate_setting_response(&parsed, clean_thread, thread_type);
    }

    let default_type = if thread_type == ThreadType::Group { 1 } else { 0 };
    let root = val
        .get("data")
        .filter(|v| !v.is_null())
        .unwrap_or(val);

    let list_opt = root
        .as_array()
        .or_else(|| root.get("info").and_then(|v| v.as_array()));
    if let Some(items) = list_opt {
        for item in items {
            let candidate = parse_translate_setting_entry(item, "", default_type);
            let item_has_type = item.get("type").is_some() || item.get("thread_type").is_some();
            if candidate.thread_id == clean_thread
                && (!item_has_type || candidate.thread_type == default_type)
            {
                return Ok(candidate);
            }
        }
        return Ok(TranslateSetting {
            thread_id: clean_thread.to_string(),
            thread_type: default_type,
            auto_enabled: false,
            src_lang: String::new(),
            des_lang: String::new(),
        });
    }

    Ok(parse_translate_setting_entry(root, clean_thread, default_type))
}

fn parse_voice_to_text_req_id(val: &serde_json::Value) -> Result<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
            return parse_voice_to_text_req_id(&parsed);
        }
    }
    let root = val.get("data").filter(|v| v.is_object()).unwrap_or(val);
    for key in ["req_id", "reqId", "requestId"] {
        if let Some(id) = root
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(id.to_string());
        }
    }
    Err(ZaloError::api(
        None,
        "Missing req_id in voice2text response",
    ))
}

fn resolve_voice_call_base(service_map: &ZpwServiceMap) -> &str {
    match ZpwServiceMap::pick(&service_map.voice_call, "voice_call") {
        Ok(url) if !url.trim().is_empty() => url.trim().trim_end_matches('/'),
        _ => DEFAULT_VOICECALL_BASE,
    }
}

fn build_call_ring_params(caller_id: &str, call_id: &str, imei: &str) -> serde_json::Value {
    serde_json::json!({
        "callerId": caller_id,
        "callId": call_id,
        "status": 0,
        "imei": imei,
    })
}

fn build_call_cancel_params(
    peer_id: &str,
    call_id: &str,
    call_type: i32,
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "callerId": peer_id,
        "callId": call_id,
        "callType": call_type,
        "status": 0,
        "imei": imei,
    })
}

fn build_call_end_params(peer_id: &str, call_id: &str, imei: &str) -> serde_json::Value {
    serde_json::json!({
        "uidTo": peer_id,
        "callId": call_id,
        "status": 3,
        "imei": imei,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_contact_card_params(
    clean_tid: &str,
    thread_type: ThreadType,
    contact_uid: &str,
    qr_code_url: &str,
    client_id: i64,
    ttl: i64,
    imei: &str,
) -> serde_json::Value {
    match thread_type {
        ThreadType::User => serde_json::json!({
            "toId": clean_tid,
            "clientId": client_id,
            "contactId": contact_uid,
            "qrCodeUrl": qr_code_url,
            "oaShortLink": "",
            "ttl": ttl,
            "imei": imei,
        }),
        ThreadType::Group => serde_json::json!({
            "grid": clean_tid,
            "visibility": 0,
            "clientId": client_id,
            "contactId": contact_uid,
            "qrCodeUrl": qr_code_url,
            "oaShortLink": "",
            "ttl": ttl,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_png_gif_webp_and_jpeg_dimensions() {
        // Minimal 1x1 PNG IHDR prefix (24 bytes)
        let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"[..]);
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(detect_image_dimensions(&png), Some((640, 480)));

        // GIF89a 320x240
        let mut gif = Vec::from(&b"GIF89a"[..]);
        gif.extend_from_slice(&320u16.to_le_bytes());
        gif.extend_from_slice(&240u16.to_le_bytes());
        assert_eq!(detect_image_dimensions(&gif), Some((320, 240)));
    }

    #[test]
    fn cloud_message_oa_splits_undos_and_logs_nonzero_error() {
        let resp = parse_cloud_message_response(
            "10001",
            "send2me_999",
            true,
            serde_json::json!({
                "error": 0,
                "hasMore": 1,
                "lastMsgId": "600",
                "groupMsgs": [
                    {
                        "msgId": "501",
                        "cliMsgId": "502",
                        "msgType": "webchat",
                        "uidFrom": "0",
                        "idTo": "0",
                        "ts": 1700000100,
                        "content": "My Cloud note"
                    },
                    {
                        "msgId": "503",
                        "cliMsgId": "504",
                        "msgType": "chat.undo",
                        "uidFrom": "0",
                        "idTo": "0",
                        "ts": 1700000101,
                        "content": { "globalMsgId": 500, "cliMsgId": 500, "deleteMsg": 1, "srcId": 10001, "destId": 10001 }
                    }
                ]
            }),
        )
        .unwrap();

        assert_eq!(resp.has_more, 1);
        assert_eq!(resp.messages.len(), 1);
        assert_eq!(resp.messages[0].thread_type, ThreadType::User);
        assert_eq!(resp.messages[0].thread_id, "send2me_999");
        assert_eq!(resp.undos.len(), 1);
        assert_eq!(resp.undos[0].thread_id, "send2me_999");
    }

    #[test]
    fn cloud_batch_messages_handles_map_and_forward_builds_wire_fields() {
        let batch = parse_cloud_batch_messages(
            "10001",
            serde_json::json!({
                "g90001": {
                    "groupMsgs": [
                        {
                            "msgId": "601",
                            "cliMsgId": "602",
                            "msgType": "webchat",
                            "uidFrom": "30003",
                            "idTo": "90001",
                            "ts": 1700000200,
                            "content": "Batch sync msg"
                        }
                    ]
                }
            }),
        )
        .unwrap();
        assert_eq!(batch.groups.get("90001").map(Vec::len), Some(1));
        assert_eq!(
            batch.groups["90001"][0].content.as_text(),
            Some("Batch sync msg")
        );

        let photo_fw = ForwardMessageInput::custom(
            forward_msg_type::PHOTO,
            serde_json::json!({ "hdUrl": "https://cdn/hd.jpg", "groupLayoutId": 12345 }),
            Some(0),
            Some(crate::models::ForwardReference {
                id: "99".into(),
                ts: 1700000300,
                log_src_type: 1,
                fw_lvl: 1,
            }),
            Some(555),
        );
        let (msg_info, decor_log, ext) = build_forward_wire_fields(&photo_fw).unwrap();
        assert!(msg_info.contains("reference"));
        assert!(decor_log.unwrap().contains("fwLvl"));
        assert!(ext.unwrap().contains("groupLayoutId"));

        let receipt = ReceiptMessageParam {
            msg_id: "10".into(),
            cli_msg_id: "11".into(),
            uid_from: "20002".into(),
            id_to: "10001".into(),
            msg_type: "webchat".into(),
            st: 7,
            at: 2,
            cmd: 501,
            ts: 1_700_000_400,
        };
        let rjson = receipt_item_json("10001", &receipt, false);
        assert_eq!(rjson["di"], "0");
        assert_eq!(rjson["st"], 7);
        assert_eq!(rjson["at"], 2);
        assert_eq!(rjson["cmd"], 501);
        assert_eq!(rjson["ts"], 1_700_000_400);

        let group_receipt = ReceiptMessageParam {
            msg_id: "20".into(),
            cli_msg_id: "21".into(),
            uid_from: "20002".into(),
            id_to: "g90001".into(),
            msg_type: "webchat".into(),
            st: 0,
            at: 0,
            cmd: 521,
            ts: 1_700_000_500,
        };
        let grjson = receipt_item_json("10001", &group_receipt, true);
        assert_eq!(grjson["di"], "90001");
        let self_group_receipt = ReceiptMessageParam {
            id_to: "10001".into(),
            ..group_receipt
        };
        let sgrjson = receipt_item_json("10001", &self_group_receipt, true);
        assert_eq!(sgrjson["di"], "10001");
    }

    #[test]
    fn status_response_minimal_png_and_cloud_delete_splitting() {
        assert_eq!(
            parse_status_response(serde_json::Value::Null).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!("")).unwrap(),
            StatusResponse { status: 0 }
        );
        assert_eq!(
            parse_status_response(serde_json::json!({ "status": 0 })).unwrap(),
            StatusResponse { status: 0 }
        );

        let png = build_minimal_png().unwrap();
        assert_eq!(detect_image_dimensions(&png), Some((1, 1)));

        assert_eq!(
            extract_uploaded_url(&serde_json::json!({ "url": "", "oriUrl": "https://cdn/v.mp4" })),
            Some("https://cdn/v.mp4".to_string())
        );

        let resp = parse_cloud_message_response(
            "10001",
            "90001",
            false,
            serde_json::json!({
                "error": 0,
                "groupMsgs": [
                    {
                        "msgId": "701",
                        "cliMsgId": "702",
                        "msgType": "chat.delete",
                        "uidFrom": "20002",
                        "idTo": "90001",
                        "ts": 1700000500,
                        "content": [{
                            "clientDelMsgId": "700",
                            "globalDelMsgId": "699",
                            "type": 1,
                            "uidFrom": "20002",
                            "uidTo": "90001"
                        }]
                    }
                ]
            }),
        )
        .unwrap();
        assert!(resp.messages.is_empty());
        assert!(resp.undos.is_empty());
        assert_eq!(resp.deletes.len(), 1);
        assert_eq!(resp.deletes[0].targets[0].global_del_msg_id, "699");

        let undo_target = UndoTarget {
            cli_msg_id: "33".into(),
            cli_msg_id_undo: "22".into(),
            global_msg_id: "11".into(),
        };
        let serialized = serde_json::to_value(&undo_target).unwrap();
        assert_eq!(serialized["globalMsgId"], "11");
        assert_eq!(serialized["cliMsgIdUndo"], "22");
        assert_eq!(serialized["cliMsgId"], "33");
    }

    #[test]
    fn wire_messaging_link_chunk_file_and_text_fixes() {
        let mut group_msg = OutgoingMessage::text("Group hello");
        group_msg.urgency = Some(Urgency::Urgent);
        let (group_params, has_mentions) =
            build_send_text_message_params(&group_msg, "90001", ThreadType::Group, 100, "imei-1")
                .unwrap();
        assert!(!has_mentions);
        assert_eq!(group_params["imei"], "imei-1");
        assert_eq!(group_params["metaData"]["urgency"], 2);

        let mut dm_quote = OutgoingMessage::text("Reply");
        dm_quote.quote = Some(SendMessageQuote {
            content: serde_json::json!({
                "href": "https://cdn/photo.jpg",
                "thumb": "https://cdn/thumb.jpg"
            }),
            msg_type: "chat.photo".into(),
            property_ext: None,
            uid_from: "20002".into(),
            msg_id: "55".into(),
            cli_msg_id: "56".into(),
            ts: 1_700_000_000,
            ttl: 0,
        });
        let (dm_params, _) =
            build_send_text_message_params(&dm_quote, "20002", ThreadType::User, 101, "imei-1")
                .unwrap();
        assert!(dm_params["qmsgAttach"].is_string());

        let uploaded = UploadedFile {
            is_video: false,
            file_url: "https://cdn/doc.pdf".into(),
            file_id: "f1".into(),
            client_file_id: 200,
            chunk_id: 1,
            checksum: "abc".into(),
            total_size: 1024,
            file_name: "doc.pdf".into(),
        };
        let file_dm = build_send_uploaded_file_params(
            &uploaded,
            "20002",
            ThreadType::User,
            5000,
            None,
            200,
            "imei-1",
        );
        assert_eq!(file_dm["extension"], "pdf");
        assert!(file_dm.get("extention").is_none());
        assert_eq!(file_dm["imei"], "imei-1");
        assert_eq!(file_dm["ttl"], 5000);

        let chunk_voice = build_upload_chunk_params(
            "20002",
            false,
            1,
            1,
            "voice.amr",
            300,
            512,
            "imei-1",
            Some("amr"),
        );
        assert!(chunk_voice.get("checksum").is_none());
        assert_eq!(chunk_voice["fileType"], "amr");

        let parsed_link = ParsedLink {
            href: "https://example.com/a".into(),
            title: String::new(),
            desc: "Summary".into(),
            src: "example.com".into(),
            thumb: "https://example.com/t.jpg".into(),
            media: crate::models::ParsedLinkMedia {
                media_type: 0,
                ..Default::default()
            },
            stream_icon: String::new(),
        };
        let link_opts = SendLinkOptions {
            msg: Some("Check this".into()),
            link: "https://example.com/a".into(),
            ttl: Some(3000),
            client_id: Some(400),
            urgency: Some(Urgency::Important),
            parsed: Some(parsed_link.clone()),
        };
        let link_user = build_send_link_params(
            &link_opts,
            &parsed_link,
            "20002",
            ThreadType::User,
            400,
            "imei-1",
            "vi",
        )
        .unwrap();
        assert_eq!(link_user["type"], 2);
        assert_eq!(link_user["title"], "https://example.com/a");
        assert!(link_user.get("mentionInfo").is_none());
        assert_eq!(link_user["language"], "vi");
        assert_eq!(link_user["imei"], "imei-1");
        assert_eq!(link_user["metaData"]["urgency"], 1);

        let mut parsed_media = parsed_link;
        parsed_media.media.media_type = 5;
        let link_group = build_send_link_params(
            &link_opts,
            &parsed_media,
            "90001",
            ThreadType::Group,
            401,
            "imei-1",
            "vi",
        )
        .unwrap();
        assert_eq!(link_group["type"], 5);
        assert_eq!(link_group["mentionInfo"], "");
        assert!(link_group.get("language").is_none());
    }

    #[test]
    fn cloud_10002_voice_types_and_bmp_dimensions() {
        let empty_10002 = parse_cloud_message_response(
            "10001",
            "90001",
            false,
            serde_json::json!({
                "error": 10002,
                "error_message": "Successful.",
                "hasMore": 1
            }),
        )
        .unwrap();
        assert_eq!(empty_10002.error, 0);
        assert_eq!(empty_10002.has_more, 0);
        assert!(empty_10002.messages.is_empty());

        let cloud_params = build_cloud_message_params(
            "90001",
            Some("12345"),
            &GetCloudMessageOptions {
                is_old: true,
                local_msg_ids: Vec::new(),
                is_oa: false,
                src: CLOUD_MSG_SRC_UNKNOWN,
            },
            "imei-1",
        );
        assert_eq!(cloud_params["src"], -1);

        let jump_params = build_cloud_message_jump_params("90001", "888", 50, true);
        assert_eq!(jump_params["groupId"], "90001");
        assert_eq!(jump_params["globalMsgId"], "888");
        assert_eq!(jump_params["count"], 50);
        assert_eq!(jump_params["msgJump"], 1);
        assert_eq!(jump_params["msgIds"], serde_json::json!([]));
        assert_eq!(jump_params["isOA"], 1);
        assert_eq!(jump_params["src"], -1);

        assert_eq!(detect_voice_file_type("voice.bin", b"#!AMR\n1234"), "amr");
        assert_eq!(
            detect_voice_file_type("voice.bin", b"RIFF\x24\x00\x00\x00WAVEfmt "),
            "wav"
        );
        assert_eq!(detect_voice_file_type("voice.m4a", b"\x00\x00\x00\x1c"), "aac");

        let voice_with_dur = build_voice_forward_msg_info("https://cdn/v.m4a", Some(3250));
        assert_eq!(voice_with_dur["duration"], 3250);
        let voice_no_dur = build_voice_forward_msg_info("https://cdn/v.m4a", Some(0));
        assert!(voice_no_dur.get("duration").is_none());

        let mut bmp_v3 = vec![0u8; 26];
        bmp_v3[0..2].copy_from_slice(b"BM");
        bmp_v3[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp_v3[18..22].copy_from_slice(&800i32.to_le_bytes());
        bmp_v3[22..26].copy_from_slice(&(-600i32).to_le_bytes());
        assert_eq!(detect_image_dimensions(&bmp_v3), Some((800, 600)));

        let mut bmp_os2 = vec![0u8; 26];
        bmp_os2[0..2].copy_from_slice(b"BM");
        bmp_os2[14..18].copy_from_slice(&12u32.to_le_bytes());
        bmp_os2[18..20].copy_from_slice(&320u16.to_le_bytes());
        bmp_os2[20..22].copy_from_slice(&240u16.to_le_bytes());
        assert_eq!(detect_image_dimensions(&bmp_os2), Some((320, 240)));
    }

    #[tokio::test]
    async fn cloud_http_10002_nretry_header_batch_chunking_and_upload_progress() {
        use std::sync::Mutex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key = "0123456789abcdef0123456789abcdef";
        let key_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, key.as_bytes());
        let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let captured_srv = Arc::clone(&captured);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let key_srv = key_b64.clone();
        let srv_handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw_req.lines().next().unwrap_or("").to_string();
                let nretry_hdr = raw_req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("nretry:"))
                    .map(|l| l.to_string())
                    .unwrap_or_default();
                captured_srv
                    .lock()
                    .unwrap()
                    .push((first_line.clone(), nretry_hdr));

                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let body = if path.starts_with("/api/cm/getoldv2") {
                    serde_json::json!({
                        "error_code": 10002,
                        "error_message": "Successful.",
                        "data": ""
                    })
                    .to_string()
                } else if path.starts_with("/api/cm/rgetv2") {
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "error": 0,
                            "hasMore": 0,
                            "msgJumpId": "888",
                            "groupMsgs": [{
                                "msgId": "888",
                                "cliMsgId": "889",
                                "msgType": "webchat",
                                "uidFrom": "20002",
                                "idTo": "90001",
                                "ts": 1700000100,
                                "content": "Jumped message"
                            }]
                        }
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc }).to_string()
                } else if path.starts_with("/api/cm/mget") {
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "g90001": {
                                "groupMsgs": [{
                                    "msgId": "901",
                                    "cliMsgId": "902",
                                    "msgType": "webchat",
                                    "uidFrom": "20002",
                                    "idTo": "90001",
                                    "ts": 1700000200,
                                    "content": "Batch ok"
                                }]
                            }
                        }
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc }).to_string()
                } else if path.starts_with("/api/message/photo_original/upload") {
                    let parsed_url = url::Url::parse(&format!("http://localhost{path}")).unwrap();
                    let enc_params = parsed_url
                        .query_pairs()
                        .find(|(k, _)| k == "params")
                        .map(|(_, v)| v.to_string())
                        .unwrap();
                    let dec: serde_json::Value =
                        serde_json::from_str(&crypto::decode_aes(&key_srv, &enc_params).unwrap())
                            .unwrap();
                    let chunk_id = dec["chunkId"].as_i64().unwrap();
                    let total_chunk = dec["totalChunk"].as_i64().unwrap();
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "finished": if chunk_id == total_chunk { 1 } else { 0 },
                            "clientFileId": 1,
                            "chunkId": chunk_id,
                            "photoId": if chunk_id == total_chunk { "photo_bmp_1" } else { "-1" },
                            "normalUrl": "https://cdn/img.bmp",
                            "hdUrl": "https://cdn/img_hd.bmp",
                            "thumbUrl": "https://cdn/img_t.bmp"
                        }
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc }).to_string()
                } else {
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": "" }).to_string()
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-test".into(),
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
        session.login_info.zpw_service_map_v3.group_cloud_message = vec![base_url.clone()];
        session.login_info.zpw_service_map_v3.file = vec![base_url];
        session.server_info.settings.features.sharefile.chunk_size_file = 20;
        let client = ZaloClient::from_session(session).unwrap();

        let hist = client
            .get_cloud_message(
                "90001",
                Some("500"),
                &GetCloudMessageOptions {
                    is_old: true,
                    local_msg_ids: Vec::new(),
                    is_oa: false,
                    src: CLOUD_MSG_SRC_UNKNOWN,
                },
            )
            .await
            .unwrap();
        assert_eq!(hist.error, 0);
        assert_eq!(hist.has_more, 0);
        assert!(hist.messages.is_empty());

        let jumped = client
            .get_cloud_message_jump("g90001", "888", 50, false)
            .await
            .unwrap();
        assert_eq!(jumped.msg_jump_id, "888");
        assert_eq!(jumped.messages.len(), 1);
        assert_eq!(jumped.messages[0].content.as_text(), Some("Jumped message"));

        let gids: Vec<String> = (1..=25).map(|i| format!("{}", 90000 + i)).collect();
        let batch = client.sync_cloud_messages_batch(&gids).await.unwrap();
        assert_eq!(batch.groups.get("90001").map(Vec::len), Some(2));

        let mut bmp = vec![0u8; 45];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&16i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&16i32.to_le_bytes());
        let ticks = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
        let ticks_cb = Arc::clone(&ticks);
        let uploaded = client
            .upload_attachment_with_progress(
                &[AttachmentInput::Bytes {
                    data: bmp,
                    filename: "test.bmp".into(),
                    width: None,
                    height: None,
                }],
                "20002",
                ThreadType::User,
                Some(Arc::new(move |done, total| {
                    ticks_cb.lock().unwrap().push((done, total));
                })),
            )
            .await
            .unwrap();
        assert_eq!(uploaded.len(), 1);
        match &uploaded[0] {
            UploadAttachmentResult::Image(img) => {
                assert_eq!(img.photo_id, "photo_bmp_1");
                assert_eq!(img.width, 16);
                assert_eq!(img.height, 16);
            }
            other => panic!("expected BMP image upload, got {other:?}"),
        }
        assert_eq!(*ticks.lock().unwrap(), vec![(20, 45), (40, 45), (45, 45)]);

        let reqs = captured.lock().unwrap();
        assert!(
            reqs[0].0.contains("nretry=0") && !reqs[0].1.to_ascii_lowercase().contains("nretry:")
        );
        assert!(
            reqs[1].0.contains("nretry=0") && !reqs[1].1.to_ascii_lowercase().contains("nretry:")
        );
        assert_eq!(
            reqs.iter()
                .filter(|(line, hdr)| line.contains("/api/cm/mget")
                    && hdr.to_ascii_lowercase().contains("nretry: 0"))
                .count(),
            2
        );
        srv_handle.abort();
    }

    #[tokio::test]
    async fn upload_cancellation_album_weighted_progress_quotes_and_mforward() {
        use std::sync::{Arc, Mutex, atomic::AtomicBool};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"1234567890123456",
        );
        let captured_requests = Arc::new(Mutex::new(Vec::<(String, serde_json::Value)>::new()));
        let captured_srv = Arc::clone(&captured_requests);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_srv = key_b64.clone();

        let srv_handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw_req.lines().next().unwrap_or("").to_string();
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let raw_body = header_end
                    .and_then(|e| buf.get(e..))
                    .map(|b| String::from_utf8_lossy(b).to_string())
                    .unwrap_or_default();

                let mut decoded_params = serde_json::Value::Null;
                if let Ok(parsed_url) = url::Url::parse(&format!("http://localhost{path}"))
                    && let Some((_, enc)) = parsed_url.query_pairs().find(|(k, _)| k == "params")
                    && let Ok(plain) = crypto::decode_aes(&key_srv, &enc)
                {
                    decoded_params = serde_json::from_str(&plain).unwrap_or(serde_json::Value::Null);
                } else if let Some((_, enc)) =
                    url::form_urlencoded::parse(raw_body.as_bytes()).find(|(k, _)| k == "params")
                    && let Ok(plain) = crypto::decode_aes(&key_srv, &enc)
                {
                    decoded_params = serde_json::from_str(&plain).unwrap_or(serde_json::Value::Null);
                }
                captured_srv
                    .lock()
                    .unwrap()
                    .push((path.to_string(), decoded_params.clone()));

                let body = if path.starts_with("/api/message/photo_original/upload") {
                    let chunk_id = decoded_params["chunkId"].as_i64().unwrap_or(1);
                    let total_chunk = decoded_params["totalChunk"].as_i64().unwrap_or(1);
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "finished": if chunk_id == total_chunk { 1 } else { 0 },
                            "clientFileId": 77,
                            "chunkId": chunk_id,
                            "photoId": if chunk_id == total_chunk { "photo_ok" } else { "-1" },
                            "normalUrl": "https://cdn/p.png",
                            "hdUrl": "https://cdn/p_hd.png",
                            "thumbUrl": "https://cdn/p_t.png"
                        }
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc }).to_string()
                } else if path.starts_with("/api/message/photo_original/send") {
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "msgId": 7001 }
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc }).to_string()
                } else if path.starts_with("/api/message/mforward")
                    || path.starts_with("/api/group/mforward")
                {
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "success": [{ "clientId": "900", "msgId": "8801" }],
                            "fail": []
                        }
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc }).to_string()
                } else {
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": "" }).to_string()
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-test".into(),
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
        session.login_info.zpw_service_map_v3.file = vec![base_url];
        session.server_info.settings.features.sharefile.chunk_size_file = 30;
        let client = ZaloClient::from_session(session).unwrap();

        let make_bmp = |len: usize| {
            let mut b = vec![0u8; len];
            b[0..2].copy_from_slice(b"BM");
            b[14..18].copy_from_slice(&40u32.to_le_bytes());
            b[18..22].copy_from_slice(&8i32.to_le_bytes());
            b[22..26].copy_from_slice(&8i32.to_le_bytes());
            b
        };

        // 1. Mid-upload cancellation aborts before chunk 2
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_cb = Arc::clone(&cancel_flag);
        let cancel_res = client
            .upload_attachment_with_progress_cancel(
                &[AttachmentInput::Bytes {
                    data: make_bmp(65),
                    filename: "cancel.bmp".into(),
                    width: None,
                    height: None,
                }],
                "20002",
                ThreadType::User,
                Some(Arc::new(move |_, _| {
                    cancel_cb.store(true, std::sync::atomic::Ordering::Release);
                })),
                Some(Arc::clone(&cancel_flag)),
            )
            .await;
        assert!(matches!(cancel_res, Err(ZaloError::Cancelled)));

        // 2. Multi-image album with quote and weighted normalized progress (30 + 60 = 90 bytes)
        let pcts = Arc::new(Mutex::new(Vec::<f32>::new()));
        let pcts_cb = Arc::clone(&pcts);
        let quote = QuoteInput {
            content: serde_json::json!("original"),
            msg_type: "webchat".into(),
            property_ext: None,
            uid_from: "20002".into(),
            msg_id: "55".into(),
            cli_msg_id: "56".into(),
            ts: 1_700_000_000,
            ttl: 0,
        };
        let album_msg = OutgoingMessage {
            msg: String::new(),
            quote: Some(quote.clone()),
            attachments: vec![
                AttachmentInput::Bytes {
                    data: make_bmp(30),
                    filename: "a.bmp".into(),
                    width: Some(8),
                    height: Some(8),
                },
                AttachmentInput::Bytes {
                    data: make_bmp(60),
                    filename: "b.bmp".into(),
                    width: Some(8),
                    height: Some(8),
                },
            ],
            ..OutgoingMessage::default()
        };
        let sent = client
            .send_message_with_progress(
                &album_msg,
                "20002",
                ThreadType::User,
                Some(Arc::new(move |p| pcts_cb.lock().unwrap().push(p))),
                None,
            )
            .await
            .unwrap();
        assert_eq!(sent.attachment.len(), 2);
        let recorded = pcts.lock().unwrap().clone();
        assert_eq!(recorded.len(), 3);
        assert!((recorded[0] - (30.0 / 90.0)).abs() < 1e-4);
        assert!((recorded[1] - (60.0 / 90.0)).abs() < 1e-4);
        assert!((recorded[2] - 1.0).abs() < 1e-4);

        // Verify quote attached to first photo_original/send
        let reqs = captured_requests.lock().unwrap().clone();
        let photo_sends: Vec<_> = reqs
            .iter()
            .filter(|(p, _)| p.starts_with("/api/message/photo_original/send"))
            .collect();
        assert_eq!(photo_sends.len(), 2);
        assert_eq!(photo_sends[0].1["qmsgId"], "55");
        assert!(photo_sends[1].1.get("qmsgId").is_none());

        // 3. Video pre-cancellation
        let pre_cancel = Arc::new(AtomicBool::new(true));
        let vid_res = client
            .upload_and_send_video_with_progress_cancel(
                "20002",
                ThreadType::User,
                Path::new("unused.mp4"),
                b"thumb",
                320,
                240,
                1000,
                "clip",
                123,
                None,
                None,
                None,
                Some(pre_cancel),
            )
            .await;
        assert!(matches!(vid_res, Err(ZaloError::Cancelled)));

        // 4. forward_messages_batch hits /api/message/mforward & /api/group/mforward
        let fw_input = ForwardMessageInput::text(
            "batch text",
            Some(5000),
            Some(crate::models::ForwardReference {
                id: "99".into(),
                ts: 1_700_000_000,
                log_src_type: 1,
                fw_lvl: 1,
            }),
            Some(900),
        );
        let fw_dm = client
            .forward_messages_batch(&fw_input, &["20002", "20003"], ThreadType::User)
            .await
            .unwrap();
        assert_eq!(fw_dm.success.len(), 1);
        let fw_grp = client
            .forward_messages_batch(&fw_input, &["g90001"], ThreadType::Group)
            .await
            .unwrap();
        assert_eq!(fw_grp.success.len(), 1);

        let all_reqs = captured_requests.lock().unwrap();
        let (_, dm_mfw) = all_reqs
            .iter()
            .find(|(p, _)| p.starts_with("/api/message/mforward"))
            .unwrap();
        assert_eq!(dm_mfw["imei"], "imei-test");
        assert_eq!(dm_mfw["toIds"][0]["toUid"], "20002");
        assert_eq!(dm_mfw["toIds"][1]["toUid"], "20003");
        assert_eq!(dm_mfw["ttl"], 5000);
        assert!(dm_mfw["decorLog"].is_string());

        let (_, grp_mfw) = all_reqs
            .iter()
            .find(|(p, _)| p.starts_with("/api/group/mforward"))
            .unwrap();
        assert_eq!(grp_mfw["grids"][0]["grid"], "90001");
        assert!(grp_mfw.get("imei").is_none());

        // 5. File params helper attaches quote cleanly
        let uploaded_file = UploadedFile {
            is_video: false,
            file_url: "https://cdn/doc.pdf".into(),
            file_id: "f1".into(),
            client_file_id: 200,
            chunk_id: 1,
            checksum: "abc".into(),
            total_size: 1024,
            file_name: "doc.pdf".into(),
        };
        let quoted_file = build_send_uploaded_file_params_with_quote(
            &uploaded_file,
            "90001",
            ThreadType::Group,
            0,
            None,
            200,
            "imei-test",
            Some(&quote),
        )
        .unwrap();
        assert_eq!(quoted_file["qmsgId"], "55");
        assert_eq!(quoted_file["qmsgOwner"], "20002");

        srv_handle.abort();
    }

    #[test]
    fn wave1_messaging_reaction_safety_ai_and_voip_helpers() {
        let batch = build_reactions_batch_params(
            "g90001",
            ThreadType::Group,
            &[
                ReactionBatchEntry::new("1001", "2001", ReactionKind::Heart),
                ReactionBatchEntry {
                    msg_id: "1001".into(),
                    cli_msg_id: "2001".into(),
                    reaction: ReactionKind::Haha,
                    client_id: Some(777),
                    msg_type: 1,
                },
            ],
            "imei-1",
            500,
        )
        .unwrap();
        assert_eq!(batch["grid"], "90001");
        assert_eq!(batch["imei"], "imei-1");
        assert_eq!(batch["react_list"].as_array().unwrap().len(), 2);
        assert_eq!(batch["react_list"][0]["clientId"], 500);
        assert_eq!(batch["react_list"][1]["clientId"], 777);
        let m0: serde_json::Value =
            serde_json::from_str(batch["react_list"][0]["message"].as_str().unwrap()).unwrap();
        assert_eq!(m0["rMsg"][0]["gMsgID"], 1001);
        assert_eq!(m0["rMsg"][0]["cMsgID"], 2001);
        assert_eq!(m0["source"], 6);

        let deliv_u =
            build_react_delivered_params("20002", ThreadType::User, &["101"], "imei-1").unwrap();
        assert!(deliv_u.get("grid").is_none());
        assert_eq!(deliv_u["msg_ids"], serde_json::json!(["101"]));

        let seen_g =
            build_react_seen_params("g90001", ThreadType::Group, &["101", "102"], "imei-1")
                .unwrap();
        assert_eq!(seen_g["seenInfos"][0]["groupId"], "90001");
        assert_eq!(seen_g["seenInfos"][0]["msgIds"], serde_json::json!(["101", "102"]));

        assert!(parse_scan_url_is_safe(&serde_json::json!({ "isSafe": true })));
        assert!(!parse_scan_url_is_safe(&serde_json::json!({ "isSafe": 0 })));

        let renew_cloud = build_renew_media_link_params(
            "999999",
            ThreadType::User,
            true,
            "chat.photo",
            r#"{"oriUrl":"https://cdn/1.jpg"}"#,
            88,
            "imei-1",
        );
        assert_eq!(renew_cloud["isGroup"], 1);
        assert_eq!(renew_cloud["toId"], "999999");

        let tr_params = build_translate_message_params(
            "pcw_1",
            "g90001",
            ThreadType::Group,
            "en",
            "vi",
            "Hello world",
        );
        assert_eq!(tr_params["type"], 1);
        assert_eq!(tr_params["msg"]["text"], "Hello world");
        assert_eq!(
            tr_params["msg"]["metadata"]["immutableItems"],
            serde_json::json!([])
        );
        assert_eq!(
            parse_translate_response(&serde_json::json!({ "reqId": "pcw_1", "text": "Xin chao" }))
                .unwrap(),
            "Xin chao"
        );
        assert_eq!(
            parse_voice_to_text_req_id(&serde_json::json!({ "req_id": "v2t-1" })).unwrap(),
            "v2t-1"
        );

        let ring = build_call_ring_params("30003", "call-1", "imei-v");
        assert_eq!(ring["callerId"], "30003");
        assert_eq!(ring["status"], 0);
        let cancel = build_call_cancel_params("30003", "call-1", 2, "imei-v");
        assert_eq!(cancel["callType"], 2);
        let end = build_call_end_params("30003", "call-1", "imei-v");
        assert_eq!(end["uidTo"], "30003");
        assert_eq!(end["status"], 3);
    }

    #[tokio::test]
    async fn upload_quick_message_photo_uses_no_type_query_and_chunk_content() {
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
        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, bool)>::new()));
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
                    let mut tmp = [0u8; 8192];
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
                                let path_q = hdr_str
                                    .lines()
                                    .next()
                                    .and_then(|l| l.split_whitespace().nth(1))
                                    .unwrap_or_default()
                                    .to_string();
                                let has_chunk_content = body_str.contains("name=\"chunkContent\"");
                                captured_srv.lock().unwrap().push((path_q, has_chunk_content));
                                let inner = serde_json::json!({
                                    "error_code": 0,
                                    "error_message": "",
                                    "data": {
                                        "isFinish": true,
                                        "photoId": 8888,
                                        "normalUrl": "https://cdn/normal.jpg",
                                        "thumbUrl": "https://cdn/thumb.jpg",
                                        "hdUrl": "https://cdn/hd.jpg"
                                    }
                                });
                                let enc = crypto::encode_aes(&key_srv, &inner.to_string()).unwrap();
                                let payload = serde_json::json!({
                                    "error_code": 0,
                                    "error_message": "",
                                    "data": enc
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
            imei: "imei-qm".into(),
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

        let uploaded = client
            .upload_quick_message_photo("quick.jpg", b"fake-jpeg-bytes", "20002")
            .await
            .unwrap();
        assert_eq!(uploaded.photo_id, 8888);
        assert_eq!(uploaded.normal_url, "https://cdn/normal.jpg");
        assert_eq!(uploaded.thumb_url, "https://cdn/thumb.jpg");
        assert_eq!(uploaded.hd_url, "https://cdn/hd.jpg");

        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].0.starts_with("/api/product/upload/photo?"));
        assert!(!reqs[0].0.contains("&type="));
        assert!(!reqs[0].0.contains("?type="));
        assert!(reqs[0].1);

        srv.abort();
    }

    #[tokio::test]
    async fn translate_setting_and_folder_zip_roundtrip_over_http() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        type CapturedReqLog = Vec<(String, String, Option<serde_json::Value>)>;
        let captured: Arc<Mutex<CapturedReqLog>> = Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..4 {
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
                let path = pq.split('?').next().unwrap_or("").to_string();
                let clen = header
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + clen {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = String::from_utf8_lossy(&buf[header_end..header_end + clen]).to_string();
                let decoded_params = body.split('&').find_map(|p| p.strip_prefix("params=")).map(
                    |enc| {
                        let b64 = percent_decode_str(enc).decode_utf8().unwrap();
                        let pt = crypto::decode_aes(&key_srv, &b64).unwrap();
                        serde_json::from_str::<serde_json::Value>(&pt).unwrap()
                    },
                );
                cap_srv
                    .lock()
                    .unwrap()
                    .push((method.clone(), path.clone(), decoded_params));

                let data_json = match path.as_str() {
                    "/api/aifeatures/translate/v1/setting" if method == "GET" => {
                        serde_json::json!({
                            "version": "9",
                            "info": [
                                {
                                    "threadId": "11111",
                                    "type": 0,
                                    "settings": { "auto": 0, "srcLang": "vi", "desLang": "en" }
                                },
                                {
                                    "threadId": "90001",
                                    "type": 1,
                                    "settings": { "auto": 1, "suggest": 1, "srcLang": "ko", "desLang": "vi" }
                                }
                            ]
                        })
                    }
                    "/api/aifeatures/translate/v1/setting" => serde_json::json!({ "status": 0 }),
                    "/api/group/asyncfile/msg" | "/api/message/asyncfile/msg" => {
                        serde_json::json!({ "msgId": "777001" })
                    }
                    other => panic!("unexpected route {method} {other}"),
                };
                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "Successful.",
                    "data": data_json,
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
            imei: "imei-tr".into(),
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
        session.login_info.zpw_service_map_v3.ai_features = vec![base.clone()];
        session.login_info.zpw_service_map_v3.file = vec![base];
        let client = ZaloClient::from_session(session).unwrap();

        let setting = client
            .get_translate_setting("g90001", ThreadType::Group)
            .await
            .unwrap();
        assert_eq!(setting.thread_id, "90001");
        assert_eq!(setting.thread_type, 1);
        assert!(setting.auto_enabled);
        assert_eq!(setting.src_lang, "ko");
        assert_eq!(setting.des_lang, "vi");

        let upd = client
            .update_translate_setting(&TranslateSetting {
                thread_id: "20002".into(),
                thread_type: 0,
                auto_enabled: true,
                src_lang: "en".into(),
                des_lang: "vi".into(),
            })
            .await
            .unwrap();
        assert_eq!(upd.status, 0);

        let uploaded = UploadedFile {
            is_video: false,
            file_id: "555".into(),
            file_url: "https://cdn/folder.zip".into(),
            checksum: "d41d8cd98f00b204e9800998ecf8427e".into(),
            file_name: "Docs".into(),
            total_size: 2048,
            client_file_id: 9901,
            chunk_id: 1,
        };
        let folder_group = client
            .send_uploaded_folder_zip(
                &uploaded,
                14,
                Some(&serde_json::json!({ "type": 1 })),
                "g90001",
                ThreadType::Group,
                0,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(folder_group.msg_id, "777001");
        assert_eq!(folder_group.file_name, "Docs.zip");

        let folder_dm = client
            .send_uploaded_folder_zip(
                &uploaded,
                3,
                None,
                "20002",
                ThreadType::User,
                0,
                None,
                Some(9902),
            )
            .await
            .unwrap();
        assert_eq!(folder_dm.client_id, 9902);

        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 4);
        assert_eq!(log[0].0, "GET");
        let upd_body = log[1].2.as_ref().unwrap();
        assert_eq!(upd_body["threadId"], "20002");
        assert_eq!(upd_body["type"], 0);
        assert_eq!(upd_body["settings"]["auto"], 1);
        assert_eq!(upd_body["settings"]["srcLang"], "en");
        assert_eq!(upd_body["settings"]["desLang"], "vi");

        let grp_body = log[2].2.as_ref().unwrap();
        assert_eq!(grp_body["grid"], "90001");
        assert_eq!(grp_body["fType"], 2);
        assert_eq!(grp_body["fileCount"], 14);
        assert_eq!(grp_body["fileName"], "Docs.zip");
        assert_eq!(grp_body["extension"], "zip");
        assert_eq!(grp_body["fdata"], r#"{"type":1}"#);

        let dm_body = log[3].2.as_ref().unwrap();
        assert_eq!(dm_body["toid"], "20002");
        assert_eq!(dm_body["imei"], "imei-tr");
        assert_eq!(dm_body["fType"], 2);
        assert_eq!(dm_body["fileCount"], 3);
        assert_eq!(dm_body["fdata"], "{}");

        srv.abort();
    }

    #[tokio::test]
    async fn oa_typing_zinstant_effects_and_location_forward_roundtrip_over_http() {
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
            for _ in 0..6 {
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
                    "/api/message/typing" => serde_json::json!({ "status": 0 }),
                    "/api/action/query" => serde_json::json!({ "ok": true }),
                    "/api/message/effects" => serde_json::json!({
                        "effects": [{
                            "id": 42,
                            "name": "Confetti",
                            "type": 1,
                            "url": "https://cdn/confetti.json",
                            "thumb": "https://cdn/confetti.png",
                            "version": 3
                        }]
                    }),
                    "/api/message/effect/get" => serde_json::json!({
                        "id": 99,
                        "name": "Tet Fireworks",
                        "url": "https://cdn/tet.json",
                        "thumb": "https://cdn/tet.png",
                        "size": 130,
                        "version": 2
                    }),
                    "/api/message/forward" | "/api/group/forward" => {
                        serde_json::json!({ "msgId": "loc_101" })
                    }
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
            imei: "imei-w1a".into(),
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
        session.login_info.zpw_service_map_v3.chat = vec![base.clone()];
        session.login_info.zpw_service_map_v3.push_act = vec![base.clone()];
        session.login_info.zpw_service_map_v3.sticker = vec![base.clone()];
        session.login_info.zpw_service_map_v3.file = vec![base];
        let client = ZaloClient::from_session(session).unwrap();

        client
            .send_typing_event_with_dest_type("555000", ThreadType::User, 5)
            .await
            .unwrap();

        let zinst = client
            .send_zinstant_action_query("555000", false, "oa_btn", "{\"k\":\"v\"}", "trk_1")
            .await
            .unwrap();
        assert_eq!(zinst["ok"], true);

        let eff = client.get_message_effect_info(42).await.unwrap().unwrap();
        assert_eq!(eff.id, 42);
        assert_eq!(eff.name, "Confetti");

        let seasonal = client.get_seasonal_effect_by_id(99).await.unwrap();
        assert_eq!(seasonal.id, 99);
        assert_eq!(seasonal.size, 130);

        let loc_info = ForwardLocationInfo {
            desc: "Ben Thanh Market".into(),
            lat: 10.7725,
            lon: 106.6980,
            place_id: "pl_1".into(),
            title: "Ben Thanh".into(),
            thumb: "https://cdn/map.png".into(),
            href: "https://maps.example/1".into(),
        };
        let loc_dm = client
            .forward_location_message("20002", false, 9001, 0, &loc_info)
            .await
            .unwrap();
        assert_eq!(loc_dm["msgId"], "loc_101");

        let loc_grp = client
            .forward_location_message("g90001", true, 9002, 60_000, &loc_info)
            .await
            .unwrap();
        assert_eq!(loc_grp["msgId"], "loc_101");

        {
            let log = captured.lock().unwrap();
            assert_eq!(log.len(), 6);
            assert_eq!(log[0].2.as_ref().unwrap()["destType"], 5);
            assert_eq!(log[0].2.as_ref().unwrap()["toid"], "555000");

            assert_eq!(log[1].1, "/api/action/query");
            assert_eq!(log[1].2.as_ref().unwrap()["destType"], 0);
            assert_eq!(log[1].2.as_ref().unwrap()["destId"], "555000");
            assert_eq!(log[1].2.as_ref().unwrap()["querySrc"], "oa_btn");

            assert_eq!(log[2].1, "/api/message/effects");
            assert_eq!(
                log[2].2.as_ref().unwrap()["effect_ids"],
                serde_json::json!([42])
            );

            assert_eq!(log[3].1, "/api/message/effect/get");
            assert_eq!(log[3].2.as_ref().unwrap()["id"], 99);
            assert_eq!(log[3].2.as_ref().unwrap()["size"], 130);

            assert_eq!(log[4].1, "/api/message/forward");
            assert_eq!(log[4].2.as_ref().unwrap()["msgType"], 7);
            assert_eq!(log[4].2.as_ref().unwrap()["toId"], "20002");
            assert_eq!(log[4].2.as_ref().unwrap()["ttl"], 0);
            let msg_info: serde_json::Value =
                serde_json::from_str(log[4].2.as_ref().unwrap()["msgInfo"].as_str().unwrap())
                    .unwrap();
            assert_eq!(msg_info["placeId"], "pl_1");
            assert_eq!(msg_info["lat"], 10.7725);

            assert_eq!(log[5].1, "/api/group/forward");
            assert_eq!(log[5].2.as_ref().unwrap()["grid"], "90001");
            assert_eq!(log[5].2.as_ref().unwrap()["msgType"], 7);
            assert_eq!(log[5].2.as_ref().unwrap()["ttl"], 60_000);
        }

        let _ = srv.await;
    }

    #[tokio::test]
    async fn upload_precheck_rejects_oversized_path_before_read_and_recognizes_video_extensions() {
        assert!(is_video_extension("mp4"));
        assert!(is_video_extension("mov"));
        assert!(is_video_extension("mkv"));
        assert!(is_video_extension("webm"));
        assert!(!is_video_extension("png"));

        let temp_path = std::env::temp_dir().join(format!(
            "zalo_proto_oversize_{}_{}.mp4",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let oversize = vec![0u8; 1024 * 1024 + 128];
        tokio::fs::write(&temp_path, &oversize).await.unwrap();

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-up".into(),
            secret_key: base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                b"0123456789abcdef",
            ),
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
        session.login_info.zpw_service_map_v3.file = vec!["http://127.0.0.1:9".into()];
        session.server_info.settings.features.sharefile.chunk_size_file = 524_288;
        session
            .server_info
            .settings
            .features
            .sharefile
            .max_size_share_file_v3 = 1;
        let client = ZaloClient::from_session(session).unwrap();

        let err = client
            .upload_attachment(
                &[AttachmentInput::Path {
                    path: temp_path.clone(),
                    width: None,
                    height: None,
                }],
                "20002",
                ThreadType::User,
            )
            .await;
        let _ = tokio::fs::remove_file(&temp_path).await;
        assert!(matches!(err, Err(ZaloError::InvalidArgument(msg)) if msg.contains("exceeds maximum size")));
    }

    #[test]
    fn parse_message_status_and_important_messages_responses() {
        let status_payload = serde_json::json!({
            "data": serde_json::json!([{
                "ids": [
                    { "id": "101", "seen": ["20002"], "deliver": ["20002", "30003"] }
                ]
            }])
            .to_string()
        });
        let statuses = parse_message_status_response(status_payload).unwrap();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].id, "101");
        assert_eq!(statuses[0].seen_uids(), vec!["20002"]);
        assert_eq!(statuses[0].deliver_uids(), vec!["20002", "30003"]);
        assert!(statuses[0].is_seen());
        assert!(statuses[0].is_delivered());

        let status_infos_obj = serde_json::json!({
            "statusInfos": [{
                "tId": "900",
                "ids": [
                    { "id": "u1", "seen": "10050", "deliver": "10055" },
                    { "id": "u2", "seen": 0, "deliver": 10055 }
                ]
            }]
        });
        let status_infos_stringified = serde_json::json!({
            "data": status_infos_obj.to_string()
        });
        for payload in [status_infos_obj, status_infos_stringified] {
            let parsed = parse_message_status_response(payload).unwrap();
            assert_eq!(parsed.len(), 2);
            assert_eq!(parsed[0].id, "u1");
            assert_eq!(parsed[0].seen_msg_id(), 10050);
            assert_eq!(parsed[0].deliver_msg_id(), 10055);
            assert_eq!(parsed[1].id, "u2");
            assert_eq!(parsed[1].seen_msg_id(), 0);
            assert_eq!(parsed[1].deliver_msg_id(), 10055);
        }

        let imp_payload = serde_json::json!({
            "message": serde_json::json!({
                "more": true,
                "msgs": [{
                    "actionId": "1",
                    "msgId": "501",
                    "cliMsgId": "502",
                    "msgType": "webchat",
                    "uidFrom": "20002",
                    "idTo": "10001",
                    "content": "hello",
                    "ts": 1700000000
                }],
                "groupMsgs": [{
                    "actionId": "2",
                    "msgId": "601",
                    "cliMsgId": "602",
                    "msgType": "webchat",
                    "uidFrom": "20002",
                    "idTo": "90001",
                    "content": "group hi",
                    "ts": 1700000001
                }]
            })
            .to_string()
        });
        let page = parse_important_messages_response("10001", imp_payload).unwrap();
        assert!(page.more);
        assert_eq!(page.msgs.len(), 1);
        assert_eq!(page.msgs[0].msg_id, "501");
        assert_eq!(page.group_msgs.len(), 1);
        assert_eq!(page.group_msgs[0].thread_id, "90001");
    }

    #[test]
    fn attachment_upload_chunk_params_plain_and_e2ee() {
        let plain_user = build_attachment_upload_chunk_params(
            "20002",
            false,
            3,
            1,
            "photo.png",
            1_700_000_000_001,
            1024,
            "imei-1",
            false,
            None,
        );
        assert_eq!(plain_user["toid"], "20002");
        assert!(plain_user.get("grid").is_none());
        assert_eq!(plain_user["totalChunk"], 3);
        assert_eq!(plain_user["chunkId"], 1);
        assert_eq!(plain_user["fileName"], "photo.png");
        assert_eq!(plain_user["clientId"], 1_700_000_000_001i64);
        assert_eq!(plain_user["totalSize"], 1024);
        assert_eq!(plain_user["imei"], "imei-1");
        assert_eq!(plain_user["isE2EE"], 0);
        assert_eq!(plain_user["jxl"], 0);
        assert!(plain_user.get("eeType").is_none());

        let e2ee_with_type = build_attachment_upload_chunk_params(
            "90001",
            true,
            2,
            2,
            "secret.bin",
            1_700_000_000_002,
            2048,
            "imei-2",
            true,
            Some("1"),
        );
        assert_eq!(e2ee_with_type["grid"], "90001");
        assert!(e2ee_with_type.get("toid").is_none());
        assert_eq!(e2ee_with_type["isE2EE"], 1);
        assert_eq!(e2ee_with_type["eeType"], "1");
        assert_eq!(e2ee_with_type["jxl"], 0);
        assert_eq!(e2ee_with_type["chunkId"], 2);

        let e2ee_no_type = build_attachment_upload_chunk_params(
            "20002",
            false,
            1,
            1,
            "cipher.jpg",
            1_700_000_000_003,
            512,
            "imei-3",
            true,
            Some("   "),
        );
        assert_eq!(e2ee_no_type["isE2EE"], 1);
        assert!(e2ee_no_type.get("eeType").is_none());
    }

    #[test]
    fn voice_call_base_normalizes_trailing_slash_and_falls_back_to_default() {
        let empty = ZpwServiceMap::default();
        assert_eq!(resolve_voice_call_base(&empty), DEFAULT_VOICECALL_BASE);

        let blank = ZpwServiceMap {
            voice_call: vec!["   ".into()],
            ..ZpwServiceMap::default()
        };
        assert_eq!(resolve_voice_call_base(&blank), DEFAULT_VOICECALL_BASE);

        let custom = ZpwServiceMap {
            voice_call: vec!["  https://vc.example.com/// ".into()],
            ..ZpwServiceMap::default()
        };
        assert_eq!(resolve_voice_call_base(&custom), "https://vc.example.com");
    }

    #[tokio::test]
    async fn call_signaling_normalizes_base_supports_group_calls_and_preserves_e2ee_dimensions() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"0123456789abcdef",
        );
        let key_srv = key_b64.clone();
        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, serde_json::Value)>::new()));
        let captured_srv = Arc::clone(&captured);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_with_slash = format!("http://{addr}/");

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw_req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");

                let mut decoded_params = serde_json::Value::Null;
                if let Ok(parsed_url) = url::Url::parse(&format!("http://localhost{path}"))
                    && let Some((_, enc)) = parsed_url.query_pairs().find(|(k, _)| k == "params")
                    && let Ok(plain) = crypto::decode_aes(&key_srv, &enc)
                {
                    decoded_params = serde_json::from_str(&plain).unwrap_or(serde_json::Value::Null);
                }
                captured_srv
                    .lock()
                    .unwrap()
                    .push((path.to_string(), decoded_params.clone()));

                let body = if path.starts_with("/api/message/photo_original/upload") {
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "finished": 1,
                            "clientFileId": 88,
                            "chunkId": 1,
                            "photoId": "e2ee_photo_1",
                            "normalUrl": "https://cdn/e2ee.jpg",
                            "hdUrl": "https://cdn/e2ee_hd.jpg",
                            "thumbUrl": "https://cdn/e2ee_t.jpg"
                        }
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc }).to_string()
                } else {
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "status": 0 }
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc }).to_string()
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-vc".into(),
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
        session.login_info.zpw_service_map_v3.voice_call = vec![base_with_slash.clone()];
        session.login_info.zpw_service_map_v3.file = vec![format!("http://{addr}")];
        session.server_info.settings.features.sharefile.chunk_size_file = 524_288;
        let client = ZaloClient::from_session(session).unwrap();

        client.send_call_ring("30003", "call-1").await.unwrap();
        client.cancel_call("30003", "call-2", 2).await.unwrap();
        client.end_call("30003", "call-3").await.unwrap();
        client
            .cancel_group_call(&serde_json::json!({ "groupId": "90001", "callId": "gc-1" }))
            .await
            .unwrap();
        client
            .end_group_call(&serde_json::json!({ "groupId": "90001", "callId": "gc-2" }))
            .await
            .unwrap();
        assert!(client.cancel_group_call(&serde_json::json!(["invalid"])).await.is_err());

        let temp_path = std::env::temp_dir().join(format!(
            "zalo_proto_e2ee_dims_{}_{}.png",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        tokio::fs::write(&temp_path, b"encrypted-png-ciphertext")
            .await
            .unwrap();

        // Fake PNG header bytes for the None test to prove header detection stays disabled in E2EE mode.
        let mut fake_png_bytes = Vec::from(&b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"[..]);
        fake_png_bytes.extend_from_slice(&999u32.to_be_bytes());
        fake_png_bytes.extend_from_slice(&888u32.to_be_bytes());

        let uploaded = client
            .upload_attachment_e2ee_with_progress_cancel(
                &[
                    AttachmentInput::Bytes {
                        data: b"encrypted-bytes".to_vec(),
                        filename: "cipher.jpg".into(),
                        width: Some(1280),
                        height: Some(720),
                    },
                    AttachmentInput::Path {
                        path: temp_path.clone(),
                        width: Some(640),
                        height: Some(480),
                    },
                    AttachmentInput::Bytes {
                        data: fake_png_bytes,
                        filename: "no_dims.png".into(),
                        width: None,
                        height: None,
                    },
                    AttachmentInput::Bytes {
                        data: b"partial-dims".to_vec(),
                        filename: "partial.jpg".into(),
                        width: Some(320),
                        height: None,
                    },
                ],
                "20002",
                ThreadType::User,
                Some("1"),
                None,
                None,
            )
            .await
            .unwrap();
        let _ = tokio::fs::remove_file(&temp_path).await;

        assert_eq!(uploaded.len(), 4);
        match &uploaded[0] {
            UploadAttachmentResult::Image(img) => {
                assert_eq!(img.width, 1280);
                assert_eq!(img.height, 720);
            }
            other => panic!("expected E2EE image result, got {other:?}"),
        }
        match &uploaded[1] {
            UploadAttachmentResult::Image(img) => {
                assert_eq!(img.width, 640);
                assert_eq!(img.height, 480);
            }
            other => panic!("expected E2EE image result, got {other:?}"),
        }
        match &uploaded[2] {
            UploadAttachmentResult::Image(img) => {
                assert_eq!(img.width, 0);
                assert_eq!(img.height, 0);
            }
            other => panic!("expected E2EE image result, got {other:?}"),
        }
        match &uploaded[3] {
            UploadAttachmentResult::Image(img) => {
                assert_eq!(img.width, 320);
                assert_eq!(img.height, 0);
            }
            other => panic!("expected E2EE image result, got {other:?}"),
        }

        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 9);
        assert!(reqs[0].0.starts_with("/api/voicecall/ringring?"));
        assert!(!reqs[0].0.starts_with("//api"));
        assert!(reqs[1].0.starts_with("/api/voicecall/cancel?"));
        assert!(reqs[2].0.starts_with("/api/voicecall/endcall?"));
        assert!(reqs[3].0.starts_with("/api/voicecall/group/cancel?"));
        assert_eq!(reqs[3].1["groupId"], "90001");
        assert_eq!(reqs[3].1["callId"], "gc-1");
        assert!(reqs[3].1.get("imei").is_none());
        assert!(reqs[4].0.starts_with("/api/voicecall/group/endcall?"));
        assert_eq!(reqs[4].1["groupId"], "90001");
        assert_eq!(reqs[4].1["callId"], "gc-2");
        assert!(reqs[4].1.get("imei").is_none());
        assert_eq!(reqs[5].1["isE2EE"], 1);
        assert_eq!(reqs[5].1["eeType"], "1");

        srv.abort();
    }

    #[tokio::test]
    async fn mixed_gif_and_image_bundle_preserves_order_and_partial_outcome() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering as AtomicOrdering},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            b"1234567890123456",
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_srv = key_b64.clone();
        let gif_seq = Arc::new(AtomicUsize::new(0));
        let photo_send_seq = Arc::new(AtomicUsize::new(0));
        let fail_second_photo = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gif_seq_srv = Arc::clone(&gif_seq);
        let photo_send_srv = Arc::clone(&photo_send_seq);
        let fail_second_srv = Arc::clone(&fail_second_photo);

        let srv_handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw_req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");

                let inner = if path.starts_with("/api/message/photo_original/upload") {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "finished": 1,
                            "clientFileId": 77,
                            "chunkId": 1,
                            "photoId": "photo_mid",
                            "normalUrl": "https://cdn/mid.png",
                            "hdUrl": "https://cdn/mid_hd.png",
                            "thumbUrl": "https://cdn/mid_t.png"
                        }
                    })
                } else if path.starts_with("/api/message/photo_original/send") {
                    let n = photo_send_srv.fetch_add(1, AtomicOrdering::SeqCst);
                    if fail_second_srv.load(AtomicOrdering::SeqCst) && n >= 2 {
                        serde_json::json!({
                            "error_code": 162,
                            "error_message": "Send photo failed",
                            "data": null
                        })
                    } else {
                        serde_json::json!({
                            "error_code": 0,
                            "error_message": "",
                            "data": { "msgId": 9001 + n as i64 }
                        })
                    }
                } else if path.starts_with("/api/message/upthumb") {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "url": "https://cdn/gif_thumb.png" }
                    })
                } else if path.starts_with("/api/message/gif") {
                    let n = gif_seq_srv.fetch_add(1, AtomicOrdering::SeqCst);
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "msgId": 9100 + n as i64 }
                    })
                } else if path.starts_with("/api/message/sms") {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "msgId": 8001 }
                    })
                } else {
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": {} })
                };

                let enc = crypto::encode_aes(&key_srv, &inner.to_string()).unwrap();
                let body =
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc })
                        .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-order".into(),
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
        session.login_info.zpw_service_map_v3.file = vec![base_url.clone()];
        session.login_info.zpw_service_map_v3.chat = vec![base_url];
        session.server_info.settings.features.sharefile.chunk_size_file = 1024;
        let client = ZaloClient::from_session(session).unwrap();

        let make_bmp = || {
            let mut b = vec![0u8; 32];
            b[0..2].copy_from_slice(b"BM");
            b[14..18].copy_from_slice(&40u32.to_le_bytes());
            b[18..22].copy_from_slice(&8i32.to_le_bytes());
            b[22..26].copy_from_slice(&8i32.to_le_bytes());
            b
        };

        let mixed = OutgoingMessage {
            msg: String::new(),
            attachments: vec![
                AttachmentInput::Bytes {
                    data: b"GIF89a-first".to_vec(),
                    filename: "first.gif".into(),
                    width: Some(10),
                    height: Some(10),
                },
                AttachmentInput::Bytes {
                    data: make_bmp(),
                    filename: "mid.bmp".into(),
                    width: Some(8),
                    height: Some(8),
                },
                AttachmentInput::Bytes {
                    data: b"GIF89a-last".to_vec(),
                    filename: "last.gif".into(),
                    width: Some(12),
                    height: Some(12),
                },
            ],
            ..OutgoingMessage::default()
        };
        let sent = client
            .send_message_with_progress(&mixed, "20002", ThreadType::User, None, None)
            .await
            .unwrap();
        assert_eq!(sent.attachment.len(), 3);
        assert_eq!(sent.attachment[0].file_name, "first.gif");
        assert_eq!(sent.attachment[0].msg_id, "9100");
        assert_eq!(sent.attachment[1].href, "https://cdn/mid.png");
        assert_eq!(sent.attachment[1].msg_id, "9001");
        assert_eq!(sent.attachment[2].file_name, "last.gif");
        assert_eq!(sent.attachment[2].msg_id, "9101");

        fail_second_photo.store(true, std::sync::atomic::Ordering::SeqCst);
        let partial_msg = OutgoingMessage {
            msg: "separate text".into(),
            attachments: vec![
                AttachmentInput::Bytes {
                    data: make_bmp(),
                    filename: "ok.bmp".into(),
                    width: Some(8),
                    height: Some(8),
                },
                AttachmentInput::Bytes {
                    data: make_bmp(),
                    filename: "fail.bmp".into(),
                    width: Some(8),
                    height: Some(8),
                },
            ],
            ..OutgoingMessage::default()
        };
        let outcome = client
            .send_message_with_partial_progress(&partial_msg, "20002", ThreadType::User, None, None)
            .await;
        assert!(matches!(
            outcome.error,
            Some(ZaloError::Api {
                code: Some(162),
                ..
            })
        ));
        assert_eq!(outcome.response.message.as_ref().map(|m| m.msg_id), Some(8001));
        assert_eq!(outcome.response.attachment.len(), 1);
        assert_eq!(outcome.response.attachment[0].msg_id, "9002");
        assert_eq!(outcome.attachment_slots.len(), 2);
        assert!(outcome.attachment_slots[0].is_some());
        assert!(outcome.attachment_slots[1].is_none());

        srv_handle.abort();
    }

    #[tokio::test]
    async fn single_image_caption_styles_and_streaming_video_upload() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let key_bytes = [0x44u8; 16];
        let key_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, key_bytes);
        let key_srv = key_b64.clone();
        let captured: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let captured_srv = Arc::clone(&captured);

        let srv_handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw_req.lines().next().unwrap_or("").to_string();
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let raw_body = header_end
                    .and_then(|e| buf.get(e..))
                    .map(|b| String::from_utf8_lossy(b).to_string())
                    .unwrap_or_default();

                let mut decoded_params = serde_json::Value::Null;
                if let Ok(parsed_url) = url::Url::parse(&format!("http://localhost{path}"))
                    && let Some((_, enc)) = parsed_url.query_pairs().find(|(k, _)| k == "params")
                    && let Ok(plain) = crypto::decode_aes(&key_srv, &enc)
                {
                    decoded_params = serde_json::from_str(&plain).unwrap_or(serde_json::Value::Null);
                } else if let Some((_, enc)) =
                    url::form_urlencoded::parse(raw_body.as_bytes()).find(|(k, _)| k == "params")
                    && let Ok(plain) = crypto::decode_aes(&key_srv, &enc)
                {
                    decoded_params = serde_json::from_str(&plain).unwrap_or(serde_json::Value::Null);
                }
                captured_srv
                    .lock()
                    .unwrap()
                    .push((path.to_string(), decoded_params.clone()));

                let inner = if path.starts_with("/api/message/photo_original/upload") {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "finished": 1,
                            "clientFileId": 88,
                            "chunkId": 1,
                            "photoId": "photo_styled",
                            "normalUrl": "https://cdn/styled.png",
                            "hdUrl": "https://cdn/styled_hd.png",
                            "thumbUrl": "https://cdn/styled_t.png"
                        }
                    })
                } else if path.starts_with("/api/message/photo_original/send") {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "msgId": 9201 }
                    })
                } else if path.starts_with("/api/message/video/thumb/upload") {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "url": "https://cdn/v_thumb.jpg" }
                    })
                } else if path.starts_with("/api/message/video/file/upload") {
                    let chunk_id = decoded_params["chunkId"].as_i64().unwrap_or(1);
                    let total_chunk = decoded_params["totalChunk"].as_i64().unwrap_or(1);
                    if chunk_id == total_chunk {
                        serde_json::json!({
                            "error_code": 0,
                            "error_message": "",
                            "data": {
                                "url": "https://cdn/video.mp4",
                                "fileId": "vf-1"
                            }
                        })
                    } else {
                        serde_json::json!({
                            "error_code": 0,
                            "error_message": "",
                            "data": { "fileId": "-1" }
                        })
                    }
                } else if path.starts_with("/api/message/forward") {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "success": [{ "clientId": "702", "msgId": "9901" }],
                            "fail": []
                        }
                    })
                } else {
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": {} })
                };

                let enc = crypto::encode_aes(&key_srv, &inner.to_string()).unwrap();
                let body =
                    serde_json::json!({ "error_code": 0, "error_message": "", "data": enc })
                        .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-stream".into(),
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
        session.login_info.zpw_service_map_v3.file = vec![base_url.clone()];
        session.login_info.zpw_service_map_v3.chat = vec![base_url];
        session.server_info.settings.features.sharefile.chunk_size_file = 1024;
        let client = ZaloClient::from_session(session).unwrap();

        let mut bmp = vec![0u8; 32];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&8i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&8i32.to_le_bytes());

        let styled_img_msg = OutgoingMessage {
            msg: "Bold caption".into(),
            styles: vec![OutgoingStyle {
                start: 0,
                len: 4,
                style: crate::models::TextStyle::Bold,
            }],
            attachments: vec![AttachmentInput::Bytes {
                data: bmp,
                filename: "cap.bmp".into(),
                width: Some(8),
                height: Some(8),
            }],
            ..OutgoingMessage::default()
        };
        let sent = client
            .send_message(&styled_img_msg, "20002", ThreadType::User)
            .await
            .unwrap();
        assert!(sent.message.is_none());
        assert_eq!(sent.attachment.len(), 1);
        assert_eq!(sent.attachment[0].msg_id, "9201");

        // Verify streaming multi-chunk video upload from disk.
        let video_path = std::env::temp_dir().join(format!(
            "zalo_proto_stream_video_{}_{}.mp4",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let video_payload = vec![0x5Au8; 2500];
        tokio::fs::write(&video_path, &video_payload).await.unwrap();

        let progress_events = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
        let progress_cb_log = Arc::clone(&progress_events);
        let video_res = client
            .upload_and_send_video_with_progress_cancel_and_quote(
                "20002",
                ThreadType::User,
                &video_path,
                b"thumb-jpeg",
                640,
                360,
                2500,
                "streamed.mp4",
                700,
                None,
                None,
                Some(Arc::new(move |done, total| {
                    progress_cb_log.lock().unwrap().push((done, total));
                })),
                None,
                None,
            )
            .await
            .unwrap();
        let _ = tokio::fs::remove_file(&video_path).await;

        assert_eq!(video_res.file_size, 2500);
        assert_eq!(video_res.video_url, "https://cdn/video.mp4");
        assert_eq!(video_res.thumb_url, "https://cdn/v_thumb.jpg");
        assert_eq!(video_res.msg_id, "9901");
        assert_eq!(
            *progress_events.lock().unwrap(),
            vec![(1024, 2500), (2048, 2500), (2500, 2500)]
        );

        let reqs = captured.lock().unwrap();
        let (_, photo_send_params) = reqs
            .iter()
            .find(|(p, _)| p.starts_with("/api/message/photo_original/send"))
            .expect("photo_original/send must be recorded");
        assert_eq!(photo_send_params["desc"], "Bold caption");
        let text_props_str = photo_send_params["textProperties"]
            .as_str()
            .expect("textProperties must be serialized on single-image caption");
        let text_props: serde_json::Value = serde_json::from_str(text_props_str).unwrap();
        assert_eq!(text_props["ver"], 0);
        assert_eq!(text_props["styles"][0]["start"], 0);
        assert_eq!(text_props["styles"][0]["len"], 4);
        assert_eq!(text_props["styles"][0]["st"], "b");

        let video_chunks: Vec<_> = reqs
            .iter()
            .filter(|(p, _)| p.starts_with("/api/message/video/file/upload"))
            .collect();
        assert_eq!(video_chunks.len(), 3);
        assert_eq!(video_chunks[0].1["chunkId"], 1);
        assert_eq!(video_chunks[1].1["chunkId"], 2);
        assert_eq!(video_chunks[2].1["chunkId"], 3);
        assert_eq!(video_chunks[2].1["totalChunk"], 3);
        assert_eq!(video_chunks[2].1["totalSize"], 2500);

        srv_handle.abort();
    }

    #[tokio::test]
    async fn send_contact_card_and_with_qr_roundtrip_over_http() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let user_params = build_contact_card_params(
            "20002",
            ThreadType::User,
            "30003",
            "https://qr.zalo.me/30003",
            11,
            0,
            "imei-cc",
        );
        assert_eq!(user_params["toId"], "20002");
        assert_eq!(user_params["contactId"], "30003");
        assert_eq!(user_params["qrCodeUrl"], "https://qr.zalo.me/30003");
        assert_eq!(user_params["imei"], "imei-cc");

        let group_params = build_contact_card_params(
            "90001",
            ThreadType::Group,
            "30003",
            "",
            12,
            60_000,
            "imei-cc",
        );
        assert_eq!(group_params["grid"], "90001");
        assert_eq!(group_params["visibility"], 0);
        assert_eq!(group_params["qrCodeUrl"], "");
        assert_eq!(group_params["ttl"], 60_000);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x55u8; 16]);
        let key_srv = key_b64.clone();
        let captured: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);

        let srv = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw_req.lines().next().unwrap_or("");
                let pq = first_line.split_whitespace().nth(1).unwrap_or("");
                let path = url::Url::parse(&format!("http://localhost{pq}"))
                    .unwrap()
                    .path()
                    .to_string();
                let raw_body = header_end
                    .and_then(|e| buf.get(e..))
                    .map(|b| String::from_utf8_lossy(b).to_string())
                    .unwrap_or_default();
                let enc = url::form_urlencoded::parse(raw_body.as_bytes())
                    .find_map(|(k, v)| (k == "params").then(|| v.into_owned()))
                    .unwrap();
                let plain = crypto::decode_aes(&key_srv, &enc).unwrap();
                let decoded_params: serde_json::Value = serde_json::from_str(&plain).unwrap();
                cap_srv.lock().unwrap().push((path, decoded_params));

                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": { "msgId": "88001" }
                });
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": crypto::encode_aes(&key_srv, &inner.to_string()).unwrap()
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
            imei: "imei-cc".into(),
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
        session.login_info.zpw_service_map_v3.chat = vec![base_url.clone()];
        session.login_info.zpw_service_map_v3.group = vec![base_url];
        let client = ZaloClient::from_session(session).unwrap();

        assert!(
            client
                .send_contact_card_with_qr("", ThreadType::User, "30003", None, None, None)
                .await
                .is_err()
        );

        let r1 = client
            .send_contact_card("20002", ThreadType::User, "30003", Some(101), Some(60_000))
            .await
            .unwrap();
        assert_eq!(r1["msgId"], "88001");

        let r2 = client
            .send_contact_card_with_qr(
                "20002",
                ThreadType::User,
                "30003",
                Some("https://qr.zalo.me/30003"),
                Some(102),
                None,
            )
            .await
            .unwrap();
        assert_eq!(r2["msgId"], "88001");

        let r3 = client
            .send_contact_card_with_qr(
                "g90001",
                ThreadType::Group,
                "30003",
                Some("https://qr.zalo.me/30003"),
                Some(103),
                Some(30_000),
            )
            .await
            .unwrap();
        assert_eq!(r3["msgId"], "88001");

        {
            let reqs = captured.lock().unwrap();
            assert_eq!(reqs.len(), 3);
            assert_eq!(reqs[0].0, "/api/message/contact");
            assert_eq!(reqs[0].1["qrCodeUrl"], "");
            assert_eq!(reqs[0].1["clientId"], 101);
            assert_eq!(reqs[0].1["ttl"], 60_000);

            assert_eq!(reqs[1].0, "/api/message/contact");
            assert_eq!(reqs[1].1["qrCodeUrl"], "https://qr.zalo.me/30003");
            assert_eq!(reqs[1].1["clientId"], 102);
            assert_eq!(reqs[1].1["ttl"], 0);

            assert_eq!(reqs[2].0, "/api/group/contact");
            assert_eq!(reqs[2].1["grid"], "90001");
            assert_eq!(reqs[2].1["qrCodeUrl"], "https://qr.zalo.me/30003");
            assert_eq!(reqs[2].1["clientId"], 103);
            assert_eq!(reqs[2].1["ttl"], 30_000);
        }

        let _ = srv.await;
    }

    #[test]
    fn build_send_photo_by_url_params_for_user_and_group() {
        let mut invalid = PhotoStickerSendOptions {
            ori_url: "   ".into(),
            width: 240,
            height: 240,
            ..Default::default()
        };
        assert!(matches!(
            build_send_photo_by_url_params(&invalid, "20002", ThreadType::User, 1, "imei-1"),
            Err(ZaloError::InvalidArgument(_))
        ));

        invalid.ori_url = "https://cdn/sticker.png".into();
        assert!(matches!(
            build_send_photo_by_url_params(&invalid, "  ", ThreadType::User, 1, "imei-1"),
            Err(ZaloError::InvalidArgument(_))
        ));
        assert!(matches!(
            build_send_photo_by_url_params(&invalid, "g  ", ThreadType::Group, 1, "imei-1"),
            Err(ZaloError::InvalidArgument(_))
        ));

        let user_opts = PhotoStickerSendOptions {
            ori_url: "https://cdn/ori.png".into(),
            hd_url: String::new(),
            thumb_url: String::new(),
            webp_url: Some("https://cdn/stk.webp".into()),
            width: 320,
            height: 320,
            thumb_width: None,
            thumb_height: None,
            content_id: Some("cid_1".into()),
            p_sticker_type: Some(1),
            src_str: Some("@STICKER".into()),
            src_type: Some(0),
            ttl: 60_000,
            client_id: Some(42),
            quote: Some(QuoteInput {
                content: serde_json::Value::String("hi".into()),
                msg_type: "webchat".into(),
                property_ext: None,
                uid_from: "20002".into(),
                msg_id: "501".into(),
                cli_msg_id: "500".into(),
                ts: 1_700_000_000,
                ttl: 0,
            }),
            urgency: Some(Urgency::Important),
        };
        let user_params =
            build_send_photo_by_url_params(&user_opts, "20002", ThreadType::User, 42, "imei-u")
                .unwrap();
        assert_eq!(user_params["clientId"], 42);
        assert_eq!(user_params["title"], "");
        assert_eq!(user_params["oriUrl"], "https://cdn/ori.png");
        assert_eq!(user_params["hdUrl"], "https://cdn/ori.png");
        assert_eq!(user_params["thumbUrl"], "https://cdn/ori.png");
        assert_eq!(user_params["width"], 320);
        assert_eq!(user_params["height"], 320);
        assert_eq!(user_params["thumb_width"], 320);
        assert_eq!(user_params["thumb_height"], 320);
        assert_eq!(user_params["contentId"], "cid_1");
        assert_eq!(user_params["zsource"], -1);
        assert_eq!(user_params["ttl"], 60_000);
        assert_eq!(user_params["toId"], "20002");
        assert_eq!(user_params["imei"], "imei-u");
        assert!(user_params.get("grid").is_none());
        assert_eq!(user_params["qmsgId"], "501");
        assert_eq!(user_params["metaData"]["urgency"], 1);

        let user_props: serde_json::Value =
            serde_json::from_str(user_params["properties"].as_str().unwrap()).unwrap();
        assert_eq!(user_props["type"], 3);
        let user_ext: serde_json::Value =
            serde_json::from_str(user_props["ext"].as_str().unwrap()).unwrap();
        assert_eq!(user_ext["sSrcStr"], "@STICKER");
        assert_eq!(user_ext["sSrcType"], 0);

        let webp_val: serde_json::Value =
            serde_json::from_str(user_params["webp"].as_str().unwrap()).unwrap();
        assert_eq!(webp_val["width"], 320);
        assert_eq!(webp_val["height"], 320);
        assert_eq!(webp_val["url"], "https://cdn/stk.webp");
        assert_eq!(webp_val["thumb"], "");

        let jcp_val: serde_json::Value =
            serde_json::from_str(user_params["jcp"].as_str().unwrap()).unwrap();
        assert_eq!(jcp_val["pStickerType"], 1);

        let group_opts = PhotoStickerSendOptions {
            ori_url: "https://cdn/g_ori.png".into(),
            hd_url: "https://cdn/g_hd.png".into(),
            thumb_url: "https://cdn/g_thumb.png".into(),
            width: 512,
            height: 512,
            thumb_width: Some(128),
            thumb_height: Some(128),
            ttl: 0,
            ..Default::default()
        };
        let group_params =
            build_send_photo_by_url_params(&group_opts, "g90001", ThreadType::Group, 99, "imei-g")
                .unwrap();
        assert_eq!(group_params["grid"], "90001");
        assert_eq!(group_params["visibility"], 0);
        assert!(group_params.get("toId").is_none());
        assert!(group_params.get("imei").is_none());
        assert!(group_params.get("contentId").is_none());
        assert!(group_params.get("webp").is_none());
        assert!(group_params.get("jcp").is_none());
        assert_eq!(group_params["hdUrl"], "https://cdn/g_hd.png");
        assert_eq!(group_params["thumbUrl"], "https://cdn/g_thumb.png");
        assert_eq!(group_params["thumb_width"], 128);
        assert_eq!(group_params["thumb_height"], 128);
        assert_eq!(group_params["zsource"], -1);
    }

    #[tokio::test]
    async fn send_photo_by_url_roundtrip_over_http_and_ori_url_fallback() {
        use std::sync::Mutex;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x44u8; 16]);
        let key_srv = key_b64.clone();
        let captured: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);

        let srv = tokio::spawn(async move {
            for idx in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw_req.lines().next().unwrap_or("");
                let pq = first_line.split_whitespace().nth(1).unwrap_or("");
                let parsed_url = url::Url::parse(&format!("http://localhost{pq}")).unwrap();
                let path = parsed_url.path().to_string();
                let raw_body = header_end
                    .and_then(|e| buf.get(e..))
                    .map(|b| String::from_utf8_lossy(b).to_string())
                    .unwrap_or_default();

                let enc = parsed_url
                    .query_pairs()
                    .find_map(|(k, v)| (k == "params").then(|| v.into_owned()))
                    .or_else(|| {
                        url::form_urlencoded::parse(raw_body.as_bytes())
                            .find_map(|(k, v)| (k == "params").then(|| v.into_owned()))
                    })
                    .unwrap();
                let plain = crypto::decode_aes(&key_srv, &enc).unwrap();
                let decoded_params: serde_json::Value = serde_json::from_str(&plain).unwrap();
                cap_srv.lock().unwrap().push((path.clone(), decoded_params));

                let inner = if path == "/api/message/photo_original/upload" {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "finished": 1,
                            "clientFileId": 55,
                            "chunkId": 1,
                            "photoId": "p_ori_only",
                            "oriUrl": "https://cdn/ori_only.png"
                        }
                    })
                } else {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "msgId": (77000 + idx).to_string() }
                    })
                };
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": crypto::encode_aes(&key_srv, &inner.to_string()).unwrap()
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
            imei: "imei-ps".into(),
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
        session.login_info.zpw_service_map_v3.file = vec![base_url];
        session.server_info.settings.features.sharefile.chunk_size_file = 4096;
        let client = ZaloClient::from_session(session).unwrap();

        let uploaded = client
            .upload_attachment(
                &[AttachmentInput::Bytes {
                    data: vec![0x89, b'P', b'N', b'G'],
                    filename: "stk.png".into(),
                    width: Some(180),
                    height: Some(180),
                }],
                "20002",
                ThreadType::User,
            )
            .await
            .unwrap();
        match &uploaded[0] {
            UploadAttachmentResult::Image(img) => {
                assert_eq!(img.normal_url, "https://cdn/ori_only.png");
                assert_eq!(img.hd_url, "https://cdn/ori_only.png");
                assert_eq!(img.thumb_url, "https://cdn/ori_only.png");
            }
            other => panic!("expected image upload result, got {other:?}"),
        }

        let opts = PhotoStickerSendOptions {
            ori_url: "https://cdn/ori_only.png".into(),
            hd_url: String::new(),
            thumb_url: String::new(),
            webp_url: Some("https://cdn/stk.webp".into()),
            width: 180,
            height: 180,
            thumb_width: None,
            thumb_height: None,
            content_id: Some("stk_cid".into()),
            p_sticker_type: Some(1),
            src_str: Some("@STICKER".into()),
            src_type: Some(0),
            ttl: 0,
            client_id: Some(901),
            quote: None,
            urgency: None,
        };

        let user_res = client
            .send_photo_by_url(&opts, "20002", ThreadType::User)
            .await
            .unwrap();
        assert_eq!(user_res.msg_id, 77001);

        let group_res = client
            .send_photo_by_url(&opts, "g90001", ThreadType::Group)
            .await
            .unwrap();
        assert_eq!(group_res.msg_id, 77002);

        {
            let reqs = captured.lock().unwrap();
            assert_eq!(reqs.len(), 3);

            assert_eq!(reqs[1].0, "/api/message/photo_url");
            assert_eq!(reqs[1].1["toId"], "20002");
            assert_eq!(reqs[1].1["zsource"], -1);
            let props_u: serde_json::Value =
                serde_json::from_str(reqs[1].1["properties"].as_str().unwrap()).unwrap();
            assert_eq!(props_u["type"], 3);
            let webp_u: serde_json::Value =
                serde_json::from_str(reqs[1].1["webp"].as_str().unwrap()).unwrap();
            assert_eq!(webp_u["url"], "https://cdn/stk.webp");

            assert_eq!(reqs[2].0, "/api/group/photo_url");
            assert_eq!(reqs[2].1["grid"], "90001");
            assert_eq!(reqs[2].1["visibility"], 0);
            assert_eq!(reqs[2].1["zsource"], -1);
            let props_g: serde_json::Value =
                serde_json::from_str(reqs[2].1["properties"].as_str().unwrap()).unwrap();
            assert_eq!(props_g["type"], 3);
        }

        let _ = srv.await;
    }

    #[tokio::test]
    async fn upload_raw_file_routes_webp_to_asyncfile_for_user_and_group() {
        use std::sync::Mutex;
        use std::time::Instant;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x44u8; 16]);
        let key_srv = key_b64.clone();
        let captured: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);

        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw_req.lines().next().unwrap_or("");
                let pq = first_line.split_whitespace().nth(1).unwrap_or("");
                let parsed_url = url::Url::parse(&format!("http://localhost{pq}")).unwrap();
                let path = parsed_url.path().to_string();
                let raw_body = header_end
                    .and_then(|e| buf.get(e..))
                    .map(|b| String::from_utf8_lossy(b).to_string())
                    .unwrap_or_default();

                let enc = parsed_url
                    .query_pairs()
                    .find_map(|(k, v)| (k == "params").then(|| v.into_owned()))
                    .or_else(|| {
                        url::form_urlencoded::parse(raw_body.as_bytes())
                            .find_map(|(k, v)| (k == "params").then(|| v.into_owned()))
                    })
                    .unwrap();
                let plain = crypto::decode_aes(&key_srv, &enc).unwrap();
                let decoded_params: serde_json::Value = serde_json::from_str(&plain).unwrap();
                cap_srv.lock().unwrap().push((path.clone(), decoded_params));

                let inner = if path == "/api/message/asyncfile/upload" {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "fileId": "fid_webp_u",
                            "clientFileId": 1,
                            "chunkId": 1,
                            "finished": 1
                        }
                    })
                } else {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "fileId": "fid_webp_g",
                            "clientFileId": 2,
                            "chunkId": 1,
                            "finished": 1
                        }
                    })
                };
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": crypto::encode_aes(&key_srv, &inner.to_string()).unwrap()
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
            imei: "imei-raw-webp".into(),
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
        session.login_info.zpw_service_map_v3.file = vec![base_url];
        session.server_info.settings.features.sharefile.chunk_size_file = 4096;
        let client = ZaloClient::from_session(session).unwrap();

        {
            let mut completed = client
                .completed_uploads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            completed.insert(
                "fid_webp_u".into(),
                (
                    Instant::now(),
                    UploadDoneData {
                        file_id: "fid_webp_u".into(),
                        file_url: "https://f41-zfcloud.zdn.vn/test/sticker.webp".into(),
                    },
                ),
            );
            completed.insert(
                "fid_webp_g".into(),
                (
                    Instant::now(),
                    UploadDoneData {
                        file_id: "fid_webp_g".into(),
                        file_url: "https://fg41.dlfl.vn/test/sticker.webp".into(),
                    },
                ),
            );
        }

        let webp_bytes = b"RIFF\x18\x00\x00\x00WEBPVP8L\x0c\x00\x00\x00\x2f\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
        let expected_md5 = hex::encode(Md5::digest(&webp_bytes));

        let user_uploaded = client
            .upload_raw_file_with_progress_cancel(
                &[AttachmentInput::Bytes {
                    data: webp_bytes.clone(),
                    filename: "sticker.webp".into(),
                    width: Some(256),
                    height: Some(256),
                }],
                "20002",
                ThreadType::User,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(user_uploaded.len(), 1);
        match &user_uploaded[0] {
            UploadAttachmentResult::Others(file) => {
                assert_eq!(file.file_url, "https://f41-zfcloud.zdn.vn/test/sticker.webp");
                assert_eq!(file.file_id, "fid_webp_u");
                assert!(!file.checksum.is_empty());
                assert_eq!(file.checksum, expected_md5);
                assert!(!file.is_video);
            }
            other => panic!("expected UploadAttachmentResult::Others, got {other:?}"),
        }

        let group_uploaded = client
            .upload_raw_file_with_progress_cancel(
                &[AttachmentInput::Bytes {
                    data: webp_bytes,
                    filename: "sticker.webp".into(),
                    width: None,
                    height: None,
                }],
                "g90001",
                ThreadType::Group,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(group_uploaded.len(), 1);
        match &group_uploaded[0] {
            UploadAttachmentResult::Others(file) => {
                assert_eq!(file.file_url, "https://fg41.dlfl.vn/test/sticker.webp");
                assert_eq!(file.file_id, "fid_webp_g");
                assert!(!file.checksum.is_empty());
                assert_eq!(file.checksum, expected_md5);
                assert!(!file.is_video);
            }
            other => panic!("expected UploadAttachmentResult::Others, got {other:?}"),
        }

        {
            let reqs = captured.lock().unwrap();
            assert_eq!(reqs.len(), 2);
            assert_eq!(reqs[0].0, "/api/message/asyncfile/upload");
            assert!(!reqs[0].0.contains("photo_original/upload"));
            assert_eq!(reqs[0].1["toid"], "20002");

            assert_eq!(reqs[1].0, "/api/group/asyncfile/upload");
            assert!(!reqs[1].0.contains("photo_original/upload"));
            assert_eq!(reqs[1].1["grid"], "g90001");
        }

        assert!(client.completed_uploads.lock().unwrap().is_empty());
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn upload_raw_file_accepts_direct_url_and_error_code_1_without_ws() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x45u8; 16]);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                    for line in hdr_str.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = header_end
                    && buf.len() >= end + content_len
                {
                    break;
                }
            }
            let inner = serde_json::json!({
                "error_code": 1,
                "error_message": "Duplicate",
                "data": {
                    "fileId": "fid_direct_1",
                    "clientFileId": 77,
                    "chunkId": 1,
                    "finished": 1,
                    "url": "https://ot145.dlfl.vn/direct/sticker.webp"
                }
            });
            let outer = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": crypto::encode_aes(&key_srv, &inner.to_string()).unwrap()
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
            imei: "imei-direct".into(),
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
        session.login_info.zpw_service_map_v3.file = vec![base_url];
        session.server_info.settings.features.sharefile.chunk_size_file = 4096;
        let client = ZaloClient::from_session(session).unwrap();

        let uploaded = client
            .upload_raw_file_with_progress_cancel(
                &[AttachmentInput::Bytes {
                    data: b"RIFF\x10\x00\x00\x00WEBPVP8L\x04\x00\x00\x00\x2f\x00\x00\x00".to_vec(),
                    filename: "direct.webp".into(),
                    width: Some(128),
                    height: Some(128),
                }],
                "20002",
                ThreadType::User,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(uploaded.len(), 1);
        match &uploaded[0] {
            UploadAttachmentResult::Others(file) => {
                assert_eq!(file.file_id, "fid_direct_1");
                assert_eq!(file.file_url, "https://ot145.dlfl.vn/direct/sticker.webp");
            }
            other => panic!("expected UploadAttachmentResult::Others, got {other:?}"),
        }
        assert!(client.upload_callbacks.lock().unwrap().is_empty());
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn upload_raw_file_recovers_via_last_chunk_replay_when_ws_file_done_missing() {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upload_url = format!("http://{addr}/api/message/asyncfile/upload");
        let key_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0x46u8; 16]);
        let key_srv = key_b64.clone();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let srv = tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    assert!(n > 0);
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let inner = if attempt == 0 {
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "fileId": "fid_replay_1",
                            "finished": 1
                        }
                    })
                } else {
                    serde_json::json!({
                        "error_code": 1,
                        "error_message": "Already exists",
                        "data": {
                            "fileId": "fid_replay_1",
                            "finished": 1,
                            "url": "https://fg41.dlfl.vn/replay/sticker.webp"
                        }
                    })
                };
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": crypto::encode_aes(&key_srv, &inner.to_string()).unwrap()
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

        let session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-replay".into(),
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
        let encrypted = crypto::encode_aes(client.secret_key(), r#"{"toid":"20002","chunkId":1}"#).unwrap();
        let slice = b"webp-bytes".to_vec();

        let done = client
            .wait_upload_done_with_replay_schedule(
                "fid_replay_1",
                None,
                &[Duration::from_millis(30)],
                Duration::from_millis(30),
                || async {
                    client
                        .replay_last_upload_chunk(
                            &upload_url,
                            "2",
                            &encrypted,
                            "replay.webp",
                            &slice,
                            "fid_replay_1",
                        )
                        .await
                },
            )
            .await
            .unwrap();

        assert_eq!(done.file_id, "fid_replay_1");
        assert_eq!(done.file_url, "https://fg41.dlfl.vn/replay/sticker.webp");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(client.upload_callbacks.lock().unwrap().is_empty());
        srv.await.unwrap();
    }

    #[test]
    fn cloud_response_parses_has_more_variants_and_effective_cursor_fallback() {
        for (raw_has_more, expected) in [
            (serde_json::json!(1), 1),
            (serde_json::json!(0), 0),
            (serde_json::json!(true), 1),
            (serde_json::json!(false), 0),
            (serde_json::json!("1"), 1),
            (serde_json::json!("true"), 1),
            (serde_json::json!("TRUE"), 1),
            (serde_json::json!("0"), 0),
        ] {
            let parsed = parse_cloud_message_response(
                "10001",
                "90001",
                true,
                serde_json::json!({
                    "error": 0,
                    "hasMore": raw_has_more,
                    "lastMsgId": "100",
                    "msgs": []
                }),
            )
            .unwrap();
            assert_eq!(parsed.has_more, expected);
        }

        let make_msg = |id: &str| crate::models::ZaloMessage {
            action_id: String::new(),
            msg_id: id.into(),
            cli_msg_id: String::new(),
            msg_type: "webchat".into(),
            uid_from: "10001".into(),
            id_to: "90001".into(),
            thread_id: "90001".into(),
            thread_type: crate::models::ThreadType::User,
            d_name: String::new(),
            ts: 0,
            status: 0,
            content: crate::models::MessageContent::Text(String::new()),
            raw_content: serde_json::Value::Null,
            notify: String::new(),
            property_ext: None,
            params_ext: None,
            text_properties: None,
            quote: None,
            mentions: Vec::new(),
            is_self: true,
            cmd: 0,
            st: 0,
            at: 0,
            ttl: 0,
            real_msg_id: String::new(),
        };

        let mut resp = GetCloudMessageResponse {
            last_msg_id: " 500 ".into(),
            min_msg_id: "400".into(),
            messages: vec![make_msg("350"), make_msg("300")],
            ..Default::default()
        };
        assert_eq!(resp.effective_cursor_id(), "500");

        resp.last_msg_id = "0".into();
        assert_eq!(resp.effective_cursor_id(), "400");

        resp.min_msg_id = "  ".into();
        resp.messages.push(make_msg("0"));
        assert_eq!(resp.effective_cursor_id(), "300");

        resp.messages.clear();
        assert_eq!(resp.effective_cursor_id(), "");
    }

    #[test]
    fn cloud_response_parses_is_old_variants_and_page_msgs() {
        for (raw_is_old, expected) in [
            (serde_json::json!(true), 1),
            (serde_json::json!("1"), 1),
            (serde_json::json!(0), 0),
            (serde_json::json!(false), 0),
            (serde_json::json!("true"), 1),
            (serde_json::json!("0"), 0),
        ] {
            let parsed = parse_cloud_message_response(
                "10001",
                "oa_777",
                true,
                serde_json::json!({
                    "error": 0,
                    "isOld": raw_is_old,
                    "hasMore": "1",
                    "lastMsgId": "900",
                    "pageMsgs": [
                        {
                            "msgId": "901",
                            "cliMsgId": "902",
                            "msgType": "webchat",
                            "uidFrom": "oa_777",
                            "idTo": "10001",
                            "ts": 1700000900,
                            "content": "OA cloud page msg"
                        }
                    ]
                }),
            )
            .unwrap();
            assert_eq!(parsed.is_old, expected);
            assert_eq!(parsed.has_more, 1);
            assert_eq!(parsed.messages.len(), 1);
            assert_eq!(parsed.messages[0].msg_id, "901");
            assert_eq!(parsed.messages[0].thread_type, ThreadType::User);
            assert_eq!(parsed.messages[0].thread_id, "oa_777");
        }
    }

    #[test]
    fn cloud_response_empty_group_msgs_does_not_mask_nonempty_msgs() {
        let parsed = parse_cloud_message_response(
            "10001",
            "send2me_1",
            true,
            serde_json::json!({
                "error": 0,
                "hasMore": 0,
                "lastMsgId": "950",
                "groupMsgs": [],
                "msgs": [
                    {
                        "msgId": "951",
                        "cliMsgId": "952",
                        "msgType": "webchat",
                        "uidFrom": "10001",
                        "idTo": "0",
                        "ts": 1700000950,
                        "content": "Cloud note in msgs"
                    }
                ]
            }),
        )
        .unwrap();
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(parsed.messages[0].msg_id, "951");
        assert_eq!(parsed.messages[0].content.as_text(), Some("Cloud note in msgs"));
        assert_eq!(parsed.messages[0].thread_type, ThreadType::User);
        assert_eq!(parsed.messages[0].thread_id, "send2me_1");
    }

    #[test]
    fn cloud_params_strip_non_numeric_ids_and_sanitize_cursor() {
        let options = GetCloudMessageOptions {
            is_old: true,
            local_msg_ids: vec![
                "8520765613925".into(),
                " 8544266097744 ".into(),
                "gev_join_1795600376797".into(),
                "gev_leave_123".into(),
                "".into(),
                "0".into(),
                "abc".into(),
            ],
            is_oa: false,
            src: CLOUD_MSG_SRC_UNKNOWN,
        };

        let p_synthetic = build_cloud_message_params(
            "90001",
            Some("gev_join_1795600376797"),
            &options,
            "imei-1",
        );
        assert_eq!(p_synthetic["globalMsgId"], "0");
        assert_eq!(
            p_synthetic["msgIds"],
            serde_json::json!(["8520765613925", "8544266097744"])
        );

        let p_zero = build_cloud_message_params("90001", Some("0"), &options, "imei-1");
        assert_eq!(p_zero["globalMsgId"], "0");

        let p_valid =
            build_cloud_message_params("90001", Some("8544266097744"), &options, "imei-1");
        assert_eq!(p_valid["globalMsgId"], "8544266097744");
    }

    #[test]
    fn cloud_params_src_explicit_and_zero_fallback() {
        use crate::models::CLOUD_MSG_SRC_LOADMORE;

        assert_eq!(GetCloudMessageOptions::default().src, CLOUD_MSG_SRC_UNKNOWN);

        let loadmore = build_cloud_message_params(
            "90001",
            Some("12345"),
            &GetCloudMessageOptions {
                is_old: true,
                local_msg_ids: Vec::new(),
                is_oa: false,
                src: CLOUD_MSG_SRC_LOADMORE,
            },
            "imei-1",
        );
        assert_eq!(loadmore["src"], CLOUD_MSG_SRC_LOADMORE);

        let zero_fallback = build_cloud_message_params(
            "90001",
            Some("12345"),
            &GetCloudMessageOptions {
                is_old: false,
                local_msg_ids: Vec::new(),
                is_oa: false,
                src: 0,
            },
            "imei-1",
        );
        assert_eq!(zero_fallback["src"], CLOUD_MSG_SRC_UNKNOWN);
    }

    #[tokio::test]
    async fn get_cloud_message_retries_server_yawning_with_nretry_and_retry_api_src() {
        use std::sync::Mutex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        use crate::models::CLOUD_MSG_SRC_LOADMORE;

        let key = "0123456789abcdef0123456789abcdef";
        let key_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, key.as_bytes());
        let captured = Arc::new(Mutex::new(Vec::<(String, i64, bool)>::new()));
        let captured_srv = Arc::clone(&captured);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_srv = key_b64.clone();

        let srv_handle = tokio::spawn(async move {
            for attempt_idx in 0..2usize {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let raw_req = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw_req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let parsed_url = url::Url::parse(&format!("http://localhost{path}")).unwrap();
                let nretry = parsed_url
                    .query_pairs()
                    .find(|(k, _)| k == "nretry")
                    .map(|(_, v)| v.to_string())
                    .unwrap_or_default();
                let enc_params = parsed_url
                    .query_pairs()
                    .find(|(k, _)| k == "params")
                    .map(|(_, v)| v.to_string())
                    .unwrap();
                let dec: serde_json::Value =
                    serde_json::from_str(&crypto::decode_aes(&key_srv, &enc_params).unwrap())
                        .unwrap();
                let src_val = dec["src"].as_i64().unwrap();
                let has_nretry_hdr = raw_req
                    .lines()
                    .any(|l| l.to_ascii_lowercase().starts_with("nretry:"));
                captured_srv
                    .lock()
                    .unwrap()
                    .push((nretry, src_val, has_nretry_hdr));

                let body = if attempt_idx == 0 {
                    let inner = serde_json::json!({
                        "error_code": -1002,
                        "error_message": "SERVER_YAWNING",
                        "data": ""
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc
                    })
                    .to_string()
                } else {
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": {
                            "error": 0,
                            "hasMore": 0,
                            "groupMsgs": [{
                                "msgId": "777",
                                "cliMsgId": "778",
                                "msgType": "webchat",
                                "uidFrom": "20002",
                                "idTo": "90001",
                                "ts": 1700000777,
                                "content": "Recovered after yawning"
                            }]
                        }
                    })
                    .to_string();
                    let enc = crypto::encode_aes(&key_srv, &inner).unwrap();
                    serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc
                    })
                    .to_string()
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-test".into(),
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
        session.login_info.zpw_service_map_v3.group_cloud_message = vec![base_url];
        let client = ZaloClient::from_session(session).unwrap();

        let resp = client
            .get_cloud_message(
                "90001",
                Some("500"),
                &GetCloudMessageOptions {
                    is_old: true,
                    local_msg_ids: Vec::new(),
                    is_oa: false,
                    src: CLOUD_MSG_SRC_LOADMORE,
                },
            )
            .await
            .unwrap();
        assert_eq!(resp.error, 0);
        assert_eq!(resp.messages.len(), 1);
        assert_eq!(resp.messages[0].msg_id, "777");
        assert_eq!(
            resp.messages[0].content.as_text(),
            Some("Recovered after yawning")
        );

        srv_handle.await.unwrap();
        let reqs = captured.lock().unwrap();
        assert_eq!(
            *reqs,
            vec![
                ("0".to_string(), i64::from(CLOUD_MSG_SRC_LOADMORE), false),
                ("1".to_string(), i64::from(CLOUD_MSG_SRC_RETRY_API), false),
            ]
        );
    }
}
