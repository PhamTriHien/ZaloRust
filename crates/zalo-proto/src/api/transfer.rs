use chrono::Utc;

use crate::client::ZaloClient;
use crate::error::{Result, ZaloError};
use crate::models::{
    BankCardItem, BankCardListResponse, BankInfo, CreateBankCardInput, SendBankCardInput,
    UpdateBankCardInput,
};

const DEFAULT_ZIMSG_BASE: &str = "https://zimsg.chat.zalo.me";

impl ZaloClient {
    fn transfer_base(&self) -> &str {
        self.service_map()
            .pick_with_extra(&self.service_map().zimsg, "zimsg")
            .unwrap_or(DEFAULT_ZIMSG_BASE)
    }

    fn effective_transfer_lang<'a>(&'a self, input_lang: &'a str) -> &'a str {
        let trimmed = input_lang.trim();
        if !trimmed.is_empty() {
            return trimmed;
        }
        let session_lang = self.language().trim();
        if session_lang.is_empty() {
            "vi"
        } else {
            session_lang
        }
    }

    /// Fetches the list of supported Vietnamese banks for QR/transfer cards (`GET /api/transfer/conf`).
    pub async fn get_bank_list(&self) -> Result<Vec<BankInfo>> {
        let base = self.transfer_base();
        let url_str = format!("{base}/api/transfer/conf");
        let val = self.get_plain_value(&url_str).await?;
        parse_bank_list(val)
    }

    /// Lists saved bank cards for the current account (`GET /api/transfer/list`).
    pub async fn list_bank_cards(&self, page: u32, limit: u32) -> Result<BankCardListResponse> {
        if limit == 0 {
            return Err(ZaloError::InvalidArgument(
                "limit must be positive".into(),
            ));
        }
        let base = self.transfer_base();
        let url_str = format!("{base}/api/transfer/list");
        let params = serde_json::json!({
            "page": page,
            "limit": limit,
        });
        let val = self.get_encrypted_value(&url_str, &params, &[]).await?;
        parse_bank_card_list(val)
    }

    /// Registers a new bank card (`POST /api/transfer/create`).
    pub async fn create_bank_card(&self, input: &CreateBankCardInput) -> Result<BankCardItem> {
        let bin = input.bin.trim();
        let bank_number = input.bank_number.trim();
        let holder_name = input.holder_name.trim();
        if bin.is_empty() || bank_number.is_empty() || holder_name.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "bin, bank_number, and holder_name are required".into(),
            ));
        }
        let base = self.transfer_base();
        let url_str = format!("{base}/api/transfer/create");
        let params = serde_json::json!({
            "bin": bin,
            "bank_number": bank_number,
            "holder_name": holder_name,
            "language": self.effective_transfer_lang(&input.language),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_bank_card_item(val)
    }

    /// Updates an existing bank card (`POST /api/transfer/update`).
    pub async fn update_bank_card(
        &self,
        input: &UpdateBankCardInput,
    ) -> Result<serde_json::Value> {
        let bin = input.bin.trim();
        let bank_number = input.bank_number.trim();
        let holder_name = input.holder_name.trim();
        if input.account_id <= 0 || bin.is_empty() || bank_number.is_empty() || holder_name.is_empty()
        {
            return Err(ZaloError::InvalidArgument(
                "account_id, bin, bank_number, and holder_name are required".into(),
            ));
        }
        let base = self.transfer_base();
        let url_str = format!("{base}/api/transfer/update");
        let params = serde_json::json!({
            "account_id": input.account_id,
            "bin": bin,
            "bank_number": bank_number,
            "holder_name": holder_name,
            "language": self.effective_transfer_lang(&input.language),
        });
        self.post_encrypted_value(&url_str, &params, &[]).await
    }

    /// Deletes a saved bank card (`POST /api/transfer/delete`).
    pub async fn delete_bank_card(
        &self,
        account_id: i64,
        is_default: bool,
        language: &str,
    ) -> Result<serde_json::Value> {
        if account_id <= 0 {
            return Err(ZaloError::InvalidArgument(
                "account_id must be positive".into(),
            ));
        }
        let base = self.transfer_base();
        let url_str = format!("{base}/api/transfer/delete");
        let params = serde_json::json!({
            "account_id": account_id,
            "is_default": is_default,
            "language": self.effective_transfer_lang(language),
        });
        self.post_encrypted_value(&url_str, &params, &[]).await
    }

    /// Sends a bank transfer / QR card message into a user or group thread (`POST /api/transfer/card`).
    pub async fn send_bank_card(&self, input: &SendBankCardInput) -> Result<serde_json::Value> {
        let bin_bank = input.bin_bank.trim();
        let num_acc_bank = input.num_acc_bank.trim();
        let name_acc_bank = input.name_acc_bank.trim();
        let raw_dest_uid = input.dest_uid.trim();
        let dest_uid = if input.dest_type == 1 {
            raw_dest_uid.strip_prefix('g').unwrap_or(raw_dest_uid)
        } else {
            raw_dest_uid
        };
        if bin_bank.is_empty()
            || num_acc_bank.is_empty()
            || name_acc_bank.is_empty()
            || dest_uid.is_empty()
        {
            return Err(ZaloError::InvalidArgument(
                "bin_bank, num_acc_bank, name_acc_bank, and dest_uid are required".into(),
            ));
        }
        let now_ms = Utc::now().timestamp_millis();
        let cli_msg_id = if input.cli_msg_id > 0 {
            input.cli_msg_id
        } else {
            now_ms
        };
        let ts_msg = if input.ts_msg > 0 {
            input.ts_msg
        } else {
            now_ms
        };

        let base = self.transfer_base();
        let url_str = format!("{base}/api/transfer/card");
        let params = serde_json::json!({
            "binBank": bin_bank,
            "numAccBank": num_acc_bank,
            "nameAccBank": name_acc_bank,
            "cliMsgId": cli_msg_id,
            "tsMsg": ts_msg,
            "destUid": dest_uid,
            "destType": input.dest_type,
        });
        self.post_encrypted_value(&url_str, &params, &[]).await
    }
}

fn parse_value_if_json_str(val: serde_json::Value) -> Result<Option<serde_json::Value>> {
    match val {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(serde_json::from_str(trimmed)?))
            }
        }
        other => Ok(Some(other)),
    }
}

fn parse_bank_list(val: serde_json::Value) -> Result<Vec<BankInfo>> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(Vec::new());
    };
    let arr_opt = match &parsed {
        serde_json::Value::Array(arr) => Some(arr),
        serde_json::Value::Object(map) => map
            .get("banks")
            .and_then(|v| v.as_array())
            .or_else(|| {
                map.get("data")
                    .and_then(|d| d.get("banks"))
                    .and_then(|v| v.as_array())
            }),
        _ => None,
    };
    let Some(arr) = arr_opt else {
        return Ok(Vec::new());
    };
    Ok(arr
        .iter()
        .filter(|v| v.is_object())
        .filter_map(|v| serde_json::from_value::<BankInfo>(v.clone()).ok())
        .collect())
}

fn parse_bank_card_list(val: serde_json::Value) -> Result<BankCardListResponse> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(BankCardListResponse::default());
    };
    if let serde_json::Value::Array(_) = &parsed {
        let bankcards: Vec<BankCardItem> = serde_json::from_value(parsed)?;
        let total = i64::try_from(bankcards.len()).unwrap_or(0);
        return Ok(BankCardListResponse {
            bankcards,
            total,
            has_more: false,
        });
    }
    let root = match parsed.get("data") {
        Some(inner) if inner.is_object() => inner.clone(),
        _ => parsed,
    };
    Ok(serde_json::from_value(root)?)
}

fn parse_bank_card_item(val: serde_json::Value) -> Result<BankCardItem> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(BankCardItem::default());
    };
    let candidate = ["bankcard", "card", "data"]
        .iter()
        .find_map(|key| parsed.get(*key).filter(|v| v.is_object()))
        .cloned()
        .unwrap_or(parsed);
    Ok(serde_json::from_value(candidate)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::ZaloSession;
    use crate::crypto;
    use crate::models::{LoginInfo, ServerInfo};
    use crate::version::ApiVersionInfo;

    #[test]
    fn parses_nested_and_top_level_bank_card_lists() {
        let nested = parse_bank_card_list(serde_json::json!({
            "data": {
                "bankcards": [{
                    "id": 77,
                    "bin": "970436",
                    "bank_name": "Vietcombank",
                    "bank_number": "0123456789",
                    "holder_name": "NGUYEN VAN A",
                    "default": 1,
                    "public": 0
                }],
                "total": 1,
                "hasMore": 1
            }
        }))
        .unwrap();
        assert_eq!(nested.total, 1);
        assert!(nested.has_more);
        assert_eq!(nested.bankcards.len(), 1);
        assert_eq!(nested.bankcards[0].account_id, 77);
        assert!(nested.bankcards[0].is_default);
        assert!(!nested.bankcards[0].is_public);

        let top_level = parse_bank_card_list(serde_json::json!({
            "bankcards": [{
                "account_id": 88,
                "bin": "970415",
                "bank_name": "VietinBank",
                "bank_number": "99887766",
                "holder_name": "TRAN VAN B",
                "is_default": false,
                "is_public": true
            }],
            "total": "1",
            "has_more": false
        }))
        .unwrap();
        assert_eq!(top_level.total, 1);
        assert!(!top_level.has_more);
        assert_eq!(top_level.bankcards[0].account_id, 88);
        assert!(!top_level.bankcards[0].is_default);
        assert!(top_level.bankcards[0].is_public);
    }

    #[tokio::test]
    async fn transfer_endpoints_roundtrip_over_http() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        type ReqRecord = (String, String, Option<serde_json::Value>);
        let captured: Arc<Mutex<Vec<ReqRecord>>> = Arc::new(Mutex::new(Vec::new()));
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
                    .push((method.clone(), pq.clone(), decoded_params));

                let data_json = match path.as_str() {
                    "/api/transfer/conf" => serde_json::json!({
                        "banks": [{
                            "bin": "970436",
                            "logo": "https://cdn/vcb.png",
                            "name": "Vietcombank",
                            "name_eng": "Bank for Foreign Trade",
                            "short_name": "VCB",
                            "search_key_word": "vietcombank vcb"
                        }]
                    }),
                    "/api/transfer/list" => serde_json::json!({
                        "data": {
                            "bankcards": [{
                                "id": 101,
                                "bin": "970436",
                                "bank_logo": "https://cdn/vcb.png",
                                "bank_name": "Vietcombank",
                                "bank_number": "100020003000",
                                "holder_name": "NGUYEN VAN A",
                                "default": 1,
                                "public": 1,
                                "created_at": 1700000000,
                                "updated_at": 1700000100
                            }],
                            "total": 1,
                            "hasMore": false
                        }
                    }),
                    "/api/transfer/create" => serde_json::json!({
                        "account_id": 102,
                        "bin": "970415",
                        "bank_name": "VietinBank",
                        "bank_number": "555666777",
                        "holder_name": "TRAN VAN B",
                        "is_default": 0,
                        "is_public": 1
                    }),
                    "/api/transfer/update" | "/api/transfer/delete" => {
                        serde_json::json!({ "status": 0 })
                    }
                    "/api/transfer/card" => serde_json::json!({ "msgId": "889900" }),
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

        let mut session = ZaloSession {
            uid: "10001".into(),
            imei: "imei-trf".into(),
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
        session.login_info.zpw_service_map_v3.zimsg = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let banks = client.get_bank_list().await.unwrap();
        assert_eq!(banks.len(), 1);
        assert_eq!(banks[0].bin, "970436");
        assert_eq!(banks[0].short_name, "VCB");

        let cards = client.list_bank_cards(1, 20).await.unwrap();
        assert_eq!(cards.total, 1);
        assert_eq!(cards.bankcards[0].account_id, 101);
        assert!(cards.bankcards[0].is_default);

        let created = client
            .create_bank_card(&CreateBankCardInput {
                bin: "970415".into(),
                bank_number: "555666777".into(),
                holder_name: "TRAN VAN B".into(),
                language: "vi".into(),
            })
            .await
            .unwrap();
        assert_eq!(created.account_id, 102);

        let upd = client
            .update_bank_card(&UpdateBankCardInput {
                account_id: 102,
                bin: "970415".into(),
                bank_number: "555666778".into(),
                holder_name: "TRAN VAN B".into(),
                language: "en".into(),
            })
            .await
            .unwrap();
        assert_eq!(upd["status"], 0);

        let del = client.delete_bank_card(102, false, "vi").await.unwrap();
        assert_eq!(del["status"], 0);

        let sent = client
            .send_bank_card(&SendBankCardInput {
                bin_bank: "970436".into(),
                num_acc_bank: "100020003000".into(),
                name_acc_bank: "NGUYEN VAN A".into(),
                cli_msg_id: 123456,
                ts_msg: 1700000200,
                dest_uid: "20002".into(),
                dest_type: 0,
            })
            .await
            .unwrap();
        assert_eq!(sent["msgId"], "889900");

        {
            let log = captured.lock().unwrap();
            assert_eq!(log.len(), 6);
            assert_eq!(log[0].0, "GET");
            assert!(log[0].1.starts_with("/api/transfer/conf?"));
            assert!(!log[0].1.contains("params="));
            assert!(log[0].2.is_none());

            assert_eq!(log[1].2.as_ref().unwrap()["page"], 1);
            assert_eq!(log[1].2.as_ref().unwrap()["limit"], 20);
            assert_eq!(log[2].0, "POST");
            assert_eq!(log[2].2.as_ref().unwrap()["bin"], "970415");
            assert_eq!(log[3].2.as_ref().unwrap()["account_id"], 102);
            assert_eq!(log[4].2.as_ref().unwrap()["is_default"], false);
            assert_eq!(log[5].2.as_ref().unwrap()["binBank"], "970436");
            assert_eq!(log[5].2.as_ref().unwrap()["destUid"], "20002");
        }

        let _ = srv.await;
    }

    #[tokio::test]
    async fn send_bank_card_strips_g_prefix_for_group_only() {
        use base64::Engine as _;
        use percent_encoding::percent_decode_str;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..2 {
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
                let pq = header
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let parsed_url = url::Url::parse(&format!("http://localhost{pq}")).unwrap();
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
                    })
                    .unwrap();
                let pt = crypto::decode_aes(&key_srv, &enc_param).unwrap();
                cap_srv
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str::<serde_json::Value>(&pt).unwrap());

                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": { "msgId": "990011" },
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

        let mut session = ZaloSession {
            uid: "10001".into(),
            imei: "imei-trf".into(),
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
        session.login_info.zpw_service_map_v3.zimsg = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        client
            .send_bank_card(&SendBankCardInput {
                bin_bank: "970436".into(),
                num_acc_bank: "100020003000".into(),
                name_acc_bank: "NGUYEN VAN A".into(),
                cli_msg_id: 123457,
                ts_msg: 1700000201,
                dest_uid: "g90001".into(),
                dest_type: 1,
            })
            .await
            .unwrap();

        client
            .send_bank_card(&SendBankCardInput {
                bin_bank: "970436".into(),
                num_acc_bank: "100020003000".into(),
                name_acc_bank: "NGUYEN VAN A".into(),
                cli_msg_id: 123458,
                ts_msg: 1700000202,
                dest_uid: "g20002".into(),
                dest_type: 0,
            })
            .await
            .unwrap();

        let err = client
            .send_bank_card(&SendBankCardInput {
                bin_bank: "970436".into(),
                num_acc_bank: "100020003000".into(),
                name_acc_bank: "NGUYEN VAN A".into(),
                cli_msg_id: 123459,
                ts_msg: 1700000203,
                dest_uid: "g".into(),
                dest_type: 1,
            })
            .await;
        assert!(matches!(err, Err(ZaloError::InvalidArgument(_))));

        {
            let log = captured.lock().unwrap();
            assert_eq!(log.len(), 2);
            assert_eq!(log[0]["destUid"], "90001");
            assert_eq!(log[0]["destType"], 1);
            assert_eq!(log[1]["destUid"], "g20002");
            assert_eq!(log[1]["destType"], 0);
        }

        let _ = srv.await;
    }
}
