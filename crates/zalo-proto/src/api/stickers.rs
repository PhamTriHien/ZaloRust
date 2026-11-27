use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use futures_util::future::join_all;
use tokio::sync::Semaphore;
use url::Url;

use crate::client::ZaloClient;
use crate::crypto;
use crate::error::{Result, ZaloError};
use crate::models::{
    GifItem, GiphyCategoryItem, PersonalizedStickerPacks, SendMessageResult, SendStickerPayload,
    StickerBasic, StickerCategory, StickerDetail, StickerSuggestKeywordsResponse,
    StickerSuggestResponse, ThreadType, ZpwServiceMap,
};

const STICKER_DETAIL_CONCURRENCY: usize = 6;

impl ZaloClient {
    /// Suggests full sticker/GIF suggestions matching `keyword` (`/api/message/sticker/suggest/stickers`).
    pub async fn get_stickers_suggest_full(&self, keyword: &str) -> Result<StickerSuggestResponse> {
        if keyword.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing keyword".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/suggest/stickers");
        let params = serde_json::json!({
            "keyword": keyword,
            "gif": 1,
            "guggy": 0,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_sticker_suggest_response(val)
    }

    /// Suggests sticker IDs matching `keyword` (`/api/message/sticker/suggest/stickers`).
    pub async fn get_stickers_suggest(&self, keyword: &str) -> Result<Vec<i64>> {
        let full = self.get_stickers_suggest_full(keyword).await?;
        Ok(full
            .sugg_sticker
            .into_iter()
            .map(|s| s.sticker_id)
            .collect())
    }

    /// Fetches trending GIFs (`/api/message/giphy/trending`).
    pub async fn get_gif_trending(&self, offset: u32, limit: u32) -> Result<Vec<GifItem>> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/giphy/trending");
        let params = serde_json::json!({
            "offset": offset,
            "limit": limit,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_gif_list(val)
    }

    /// Fetches sticker suggest trigger keywords (`GET /api/message/sticker/suggest/keywords`).
    pub async fn get_sticker_suggest_keywords(&self) -> Result<StickerSuggestKeywordsResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/suggest/keywords");
        let params = serde_json::json!({
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_sticker_suggest_keywords_response(val)
    }

    /// Lists GIPHY categories (`GET /api/message/giphy/cates`).
    pub async fn get_giphy_categories(
        &self,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<GiphyCategoryItem>> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/giphy/cates");
        let params = serde_json::json!({
            "offset": offset,
            "limit": limit,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_giphy_categories_list(val)
    }

    /// Fetches GIFs inside a GIPHY category (`GET /api/message/giphy/gifs`).
    pub async fn get_giphy_gifs(
        &self,
        cate_id: i64,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<GifItem>> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/giphy/gifs");
        let params = serde_json::json!({
            "cateId": cate_id,
            "offset": offset,
            "limit": limit,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_gif_list(val)
    }

    /// Searches GIFs matching `keyword` (`/api/message/giphy/search`).
    pub async fn search_gif(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<GifItem>> {
        if keyword.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing keyword".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/giphy/search");
        let params = serde_json::json!({
            "keyword": keyword,
            "offset": offset,
            "limit": limit,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_gif_list(val)
    }

    /// Searches stickers matching `keyword` (`/api/message/sticker/search`).
    pub async fn search_sticker(
        &self,
        keyword: &str,
        limit: u32,
    ) -> Result<Vec<StickerBasic>> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/search");
        let params = serde_json::json!({
            "keyword": keyword,
            "limit": limit,
            "srcType": 0,
            "imei": self.imei(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_vec_lenient_from_value(val)
    }

    /// Fetches full details for sticker IDs (`/api/message/sticker/sticker_detail`), max 6 in flight.
    pub async fn get_stickers_detail(&self, sticker_ids: &[i64]) -> Result<Vec<StickerDetail>> {
        if sticker_ids.is_empty() {
            return Err(ZaloError::InvalidArgument("Missing sticker_ids".into()));
        }
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/sticker_detail");
        let sem = Arc::new(Semaphore::new(STICKER_DETAIL_CONCURRENCY));

        let tasks = sticker_ids.iter().map(|&sid| {
            let url_ref = &url_str;
            let sem = Arc::clone(&sem);
            async move {
                let _permit = sem.acquire_owned().await.ok()?;
                let params = serde_json::json!({ "sid": sid });
                match self
                    .get_encrypted_json::<StickerDetail>(url_ref, &params, &[])
                    .await
                {
                    Ok(detail) => Some(detail),
                    Err(err) => {
                        tracing::warn!(sid, error = %err, "Failed to fetch sticker detail");
                        None
                    }
                }
            }
        });

        let results = join_all(tasks).await;
        Ok(results.into_iter().flatten().collect())
    }

    /// Fetches sticker categories (`/api/message/sticker/category/list/v2`).
    pub async fn get_sticker_categories(&self) -> Result<Vec<StickerCategory>> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/category/list/v2");
        let encrypted = crypto::encode_aes(self.secret_key(), "")?;
        let url = self
            .http
            .make_url(&url_str, &[("params", &encrypted)], true)?;
        let resp = self.http.get(url, None).await?;
        let mut val = self
            .http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await?;

        if let Some(s) = val.as_str() {
            if s.trim().is_empty() {
                return Ok(Vec::new());
            }
            val = serde_json::from_str(s)?;
        }
        if val.is_null() {
            return Ok(Vec::new());
        }

        let cdn_arr = match val
            .get("dataUrl")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw_url) => {
                let https_url = if let Some(rest) = raw_url.strip_prefix("http://") {
                    format!("https://{rest}")
                } else {
                    raw_url.to_string()
                };
                let cdn_url = Url::parse(&https_url)?;
                self.fetch_sticker_categories_from_cdn(cdn_url).await
            }
            None => None,
        };

        Ok(parse_sticker_categories(&val, cdn_arr.as_deref()))
    }

    async fn fetch_sticker_categories_from_cdn(&self, url: Url) -> Option<Vec<serde_json::Value>> {
        let resp = match self.http.get(url, None).await {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(error = %err, "Failed to fetch sticker categories from dataUrl");
                return None;
            }
        };
        if !resp.status().is_success() {
            tracing::warn!(
                status = %resp.status(),
                "Sticker categories dataUrl returned non-success status"
            );
            return None;
        }
        let parsed: serde_json::Value = match resp.json().await {
            Ok(v) => v,
            Err(err) => {
                tracing::warn!(error = %err, "Failed to parse sticker categories JSON from dataUrl");
                return None;
            }
        };
        match parsed {
            serde_json::Value::Array(arr) => Some(arr),
            _ => {
                tracing::warn!(
                    "Sticker categories dataUrl returned non-array JSON; falling back to inline data"
                );
                None
            }
        }
    }

    /// Fetches all stickers belonging to a category (`/api/message/sticker/category/sticker_detail`).
    pub async fn get_sticker_category_detail(
        &self,
        cate_id: i64,
    ) -> Result<Vec<StickerDetail>> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/category/sticker_detail");
        let params = serde_json::json!({
            "cid": cate_id.to_string(),
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_vec_lenient_from_value(val)
    }

    /// Fetches recommended sticker packs/categories (`/api/message/sticker/recommended`, no `params`).
    pub async fn get_recommended_stickers(&self) -> Result<serde_json::Value> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/recommended");
        self.get_plain_value(&url_str).await
    }

    /// Fetches metadata for a single sticker category (`/api/message/sticker/category/detail`).
    pub async fn get_sticker_category_data(&self, cid: i64) -> Result<serde_json::Value> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/category/detail");
        let params = serde_json::json!({
            "cid": cid,
        });
        self.get_encrypted_value(&url_str, &params, &[]).await
    }

    /// Sends a sticker to a user or group thread.
    pub async fn send_sticker(
        &self,
        sticker: &SendStickerPayload,
        thread_id: &str,
        thread_type: ThreadType,
        client_id: Option<i64>,
        ttl: Option<i64>,
    ) -> Result<SendMessageResult> {
        if thread_id.trim().is_empty() {
            return Err(ZaloError::InvalidArgument("Missing thread_id".into()));
        }
        if sticker.id == 0 || sticker.sticker_type == 0 {
            return Err(ZaloError::InvalidArgument(
                "Sticker id and sticker_type must be non-zero".into(),
            ));
        }

        let url_str = match thread_type {
            ThreadType::User => {
                let base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
                format!("{base}/api/message/sticker")
            }
            ThreadType::Group => {
                let base = ZpwServiceMap::pick(&self.service_map().group, "group")?;
                format!("{base}/api/group/sticker")
            }
        };

        let client_id = client_id.unwrap_or_else(|| Utc::now().timestamp_millis());
        let params = build_send_sticker_params(
            sticker,
            thread_id,
            thread_type,
            client_id,
            self.imei(),
            ttl,
        );

        self.post_encrypted_json(&url_str, &params, &[("nretry", "0")])
            .await
    }

    /// Fetches the user's personalized sticker category list (`/api/message/sticker/personalized/list`).
    pub async fn get_personalized_sticker_packs(&self) -> Result<PersonalizedStickerPacks> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/personalized/list");
        let params = build_personalized_sticker_list_params(self.imei());
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_personalized_sticker_packs(val)
    }

    /// Updates the user's personalized sticker category list (`/api/message/sticker/personalized/update`).
    pub async fn update_personalized_sticker_packs(
        &self,
        version: i64,
        sticker_cates: &[i64],
    ) -> Result<PersonalizedStickerPacks> {
        let base = ZpwServiceMap::pick(&self.service_map().sticker, "sticker")?;
        let url_str = format!("{base}/api/message/sticker/personalized/update");
        let params = build_personalized_sticker_update_params(version, sticker_cates, self.imei());
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_personalized_sticker_packs(val)
    }
}

fn build_personalized_sticker_list_params(imei: &str) -> serde_json::Value {
    serde_json::json!({ "imei": imei })
}

fn build_personalized_sticker_update_params(
    version: i64,
    sticker_cates: &[i64],
    imei: &str,
) -> serde_json::Value {
    serde_json::json!({
        "version": version,
        "sticker_cates": sticker_cates,
        "imei": imei,
    })
}

fn parse_personalized_sticker_packs(val: serde_json::Value) -> Result<PersonalizedStickerPacks> {
    if val.is_null() {
        return Ok(PersonalizedStickerPacks::default());
    }
    if let serde_json::Value::String(ref s) = val {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
            return Ok(PersonalizedStickerPacks::default());
        }
        return Ok(serde_json::from_str(trimmed)?);
    }
    Ok(serde_json::from_value(val)?)
}

fn build_send_sticker_params(
    sticker: &SendStickerPayload,
    thread_id: &str,
    thread_type: ThreadType,
    client_id: i64,
    imei: &str,
    ttl: Option<i64>,
) -> serde_json::Value {
    let mut params = serde_json::Map::new();
    params.insert("stickerId".into(), serde_json::json!(sticker.id));
    params.insert("cateId".into(), serde_json::json!(sticker.cate_id));
    params.insert("type".into(), serde_json::json!(sticker.sticker_type));
    params.insert("clientId".into(), serde_json::json!(client_id));
    params.insert("imei".into(), serde_json::json!(imei));
    params.insert("zsource".into(), serde_json::json!(101));
    params.insert("ttl".into(), serde_json::json!(ttl.unwrap_or(0)));
    match thread_type {
        ThreadType::User => {
            params.insert("toid".into(), serde_json::json!(thread_id));
        }
        ThreadType::Group => {
            params.insert("grid".into(), serde_json::json!(thread_id));
        }
    }
    serde_json::Value::Object(params)
}

fn parse_sticker_suggest_response(mut val: serde_json::Value) -> Result<StickerSuggestResponse> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(StickerSuggestResponse::default());
        }
        val = serde_json::from_str(trimmed)?;
    }
    if val.is_null() {
        return Ok(StickerSuggestResponse::default());
    }
    Ok(serde_json::from_value(val)?)
}

fn parse_gif_list(mut val: serde_json::Value) -> Result<Vec<GifItem>> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        val = serde_json::from_str(trimmed)?;
    }
    if val.is_null() {
        return Ok(Vec::new());
    }
    let arr_val = if val.is_array() {
        val
    } else if let Some(inner) = val
        .get("gifs")
        .or_else(|| val.get("items"))
        .or_else(|| val.get("data"))
        .cloned()
    {
        inner
    } else {
        return Ok(Vec::new());
    };
    parse_vec_lenient_from_value(arr_val)
}

fn parse_sticker_suggest_keywords_response(
    mut val: serde_json::Value,
) -> Result<StickerSuggestKeywordsResponse> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(StickerSuggestKeywordsResponse::default());
        }
        val = serde_json::from_str(trimmed)?;
    }
    if val.is_null() {
        return Ok(StickerSuggestKeywordsResponse::default());
    }
    if val.is_array() {
        let keywords: Vec<String> = parse_vec_lenient_from_value(val)?;
        return Ok(StickerSuggestKeywordsResponse {
            keywords,
            ..Default::default()
        });
    }
    let root = val
        .get("data")
        .filter(|v| v.is_object() || v.is_array())
        .cloned()
        .unwrap_or(val);
    if root.is_array() {
        let keywords: Vec<String> = parse_vec_lenient_from_value(root)?;
        return Ok(StickerSuggestKeywordsResponse {
            keywords,
            ..Default::default()
        });
    }
    Ok(serde_json::from_value(root)?)
}

fn parse_giphy_categories_list(mut val: serde_json::Value) -> Result<Vec<GiphyCategoryItem>> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        val = serde_json::from_str(trimmed)?;
    }
    if val.is_null() {
        return Ok(Vec::new());
    }
    let arr_val = if val.is_array() {
        val
    } else if let Some(inner) = val
        .get("cates")
        .or_else(|| val.get("categories"))
        .or_else(|| val.get("items"))
        .or_else(|| val.get("data"))
        .cloned()
    {
        inner
    } else {
        return Ok(Vec::new());
    };
    parse_vec_lenient_from_value(arr_val)
}

fn parse_vec_lenient_from_value<T: serde::de::DeserializeOwned>(
    mut val: serde_json::Value,
) -> Result<Vec<T>> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        val = serde_json::from_str(trimmed)?;
    }
    if val.is_null() {
        return Ok(Vec::new());
    }
    let Some(arr) = val.as_array() else {
        return Ok(Vec::new());
    };
    Ok(arr
        .iter()
        .filter_map(|item| serde_json::from_value::<T>(item.clone()).ok())
        .collect())
}

fn parse_sticker_categories(
    val: &serde_json::Value,
    cdn_arr: Option<&[serde_json::Value]>,
) -> Vec<StickerCategory> {
    let excluded: HashSet<i64> = val
        .get("exCateIds")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|el| {
                    el.as_i64()
                        .or_else(|| el.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                })
                .collect()
        })
        .unwrap_or_default();

    let items: &[serde_json::Value] = cdn_arr
        .or_else(|| val.get("data").and_then(|v| v.as_array()).map(Vec::as_slice))
        .unwrap_or(&[]);

    let mut categories: Vec<StickerCategory> = items
        .iter()
        .filter_map(|item| {
            let mut cate = match serde_json::from_value::<StickerCategory>(item.clone()) {
                Ok(c) => c,
                Err(err) => {
                    tracing::warn!(error = %err, "Skipping malformed sticker category item");
                    return None;
                }
            };
            if cate.icon_url.is_empty()
                && let Some(icon) = item.get("icon").and_then(|v| v.as_str())
            {
                cate.icon_url = icon.to_string();
            }
            if cate.id <= 0 || excluded.contains(&cate.id) {
                return None;
            }
            Some(cate)
        })
        .collect();

    categories.sort_by(|a, b| {
        b.cate_type
            .cmp(&a.cate_type)
            .then_with(|| a.status.cmp(&b.status))
    });
    categories
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_filters_and_sorts_sticker_categories() {
        let envelope = serde_json::json!({
            "dataUrl": "http://cdn.example/cates.json",
            "cs": "abc",
            "exCateIds": [20, "30"],
            "data": [
                { "id": 1, "name": "Inline fallback", "iconUrl": "https://x/1.png", "status": 1, "type": 1 }
            ]
        });

        let cdn = vec![
            serde_json::json!({ "id": 0, "name": "Zero", "iconUrl": "https://x/0.png", "status": 1, "type": 3 }),
            serde_json::json!({ "id": -5, "name": "Neg", "iconUrl": "https://x/n.png", "status": 1, "type": 3 }),
            serde_json::json!({ "id": 20, "name": "Excluded", "iconUrl": "https://x/20.png", "status": 1, "type": 3 }),
            serde_json::json!({ "id": 30, "name": "ExcludedStr", "iconUrl": "https://x/30.png", "status": 1, "type": 3 }),
            serde_json::json!({ "cate_id": 10, "name": "LowType", "iconUrl": "https://x/10.png", "status": 1, "type": 1 }),
            serde_json::json!({ "id": 11, "name": "HighTypeStatus2", "iconUrl": "https://x/11.png", "status": 2, "type": 3 }),
            serde_json::json!({ "id": 12, "name": "HighTypeStatus1", "icon": "https://x/12.png", "status": 1, "type": 3 }),
        ];

        let from_cdn = parse_sticker_categories(&envelope, Some(&cdn));
        assert_eq!(
            from_cdn.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![12, 11, 10]
        );
        assert_eq!(from_cdn[0].icon_url, "https://x/12.png");

        let from_fallback = parse_sticker_categories(&envelope, None);
        assert_eq!(from_fallback.len(), 1);
        assert_eq!(from_fallback[0].id, 1);
    }

    #[test]
    fn parses_gif_trending_search_and_sticker_suggest() {
        let gifs = parse_gif_list(serde_json::json!([
            { "gifId": 101, "gifUrl": "https://cdn/1.gif", "thumbUrl": "https://cdn/1.png", "width": "200", "height": 150, "title": "wave" },
            null
        ]))
        .unwrap();
        assert_eq!(gifs.len(), 1);
        assert_eq!(gifs[0].id, "101");
        assert_eq!(gifs[0].width, 200);

        assert!(parse_gif_list(serde_json::Value::String(String::new())).unwrap().is_empty());

        let sugg = parse_sticker_suggest_response(serde_json::json!({
            "expired_time": "3600",
            "sugg_sticker": [
                { "sticker_id": 500, "cate_id": 12, "type": "2", "text": "hi" }
            ],
            "sugg_gif": [
                { "id": "g1", "url": "https://cdn/g1.gif", "thumb": "https://cdn/g1.png" }
            ]
        }))
        .unwrap();
        assert_eq!(sugg.expired_time, 3600);
        assert_eq!(sugg.sugg_sticker.len(), 1);
        assert_eq!(sugg.sugg_sticker[0].sticker_type, 2);
        assert_eq!(sugg.sugg_gif.len(), 1);
    }

    #[test]
    fn send_sticker_params_include_ttl() {
        let payload = SendStickerPayload {
            id: 123,
            cate_id: 45,
            sticker_type: 3,
        };
        let user_params =
            build_send_sticker_params(&payload, "20002", ThreadType::User, 999, "imei-1", None);
        assert_eq!(user_params["ttl"], 0);
        assert_eq!(user_params["toid"], "20002");

        let group_params = build_send_sticker_params(
            &payload,
            "90001",
            ThreadType::Group,
            999,
            "imei-1",
            Some(60_000),
        );
        assert_eq!(group_params["ttl"], 60_000);
        assert_eq!(group_params["grid"], "90001");

        let list_params = build_personalized_sticker_list_params("imei-1");
        assert_eq!(list_params["imei"], "imei-1");

        let upd_params = build_personalized_sticker_update_params(5, &[100, 200], "imei-1");
        assert_eq!(upd_params["version"], 5);
        assert_eq!(upd_params["sticker_cates"], serde_json::json!([100, 200]));
        assert_eq!(upd_params["imei"], "imei-1");

        let parsed = parse_personalized_sticker_packs(serde_json::json!({
            "version": 8,
            "sticker_cates": [100, "200"]
        }))
        .unwrap();
        assert_eq!(parsed.version, 8);
        assert_eq!(parsed.sticker_cates, vec![100, 200]);
    }

    #[tokio::test]
    async fn recommended_stickers_and_category_data_endpoints() {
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
        let seen_paths = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_srv = seen_paths.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let key_srv = key_srv.clone();
                let seen_srv = seen_srv.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path_q = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or_default()
                        .to_string();
                    seen_srv.lock().unwrap().push(path_q.clone());
                    let inner = if path_q.starts_with("/api/message/sticker/recommended") {
                        serde_json::json!({
                            "error_code": 0,
                            "error_message": "",
                            "data": [{ "id": 10 }]
                        })
                    } else {
                        serde_json::json!({
                            "error_code": 0,
                            "error_message": "",
                            "data": { "id": 55, "name": "Pack" }
                        })
                    };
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
                });
            }
        });

        let mut session = crate::auth::ZaloSession {
            uid: "10001".into(),
            imei: "imei-stk".into(),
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
        session.login_info.zpw_service_map_v3.sticker = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let rec = client.get_recommended_stickers().await.unwrap();
        assert_eq!(rec[0]["id"], 10);

        let cat = client.get_sticker_category_data(55).await.unwrap();
        assert_eq!(cat["id"], 55);

        let paths = seen_paths.lock().unwrap();
        let rec_req = paths
            .iter()
            .find(|p| p.starts_with("/api/message/sticker/recommended"))
            .unwrap();
        assert!(!rec_req.contains("params="));
        assert!(
            paths
                .iter()
                .any(|p| p.starts_with("/api/message/sticker/category/detail") && p.contains("params="))
        );

        srv.abort();
    }
}
