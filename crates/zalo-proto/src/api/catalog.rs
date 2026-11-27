use chrono::Utc;

use crate::client::ZaloClient;
use crate::error::{Result, ZaloError};
pub use crate::models::{
    CatalogItem, CatalogListResponse, CreateProductInput, ProductItem, ProductListResponse,
    UpdateProductInput,
};
use crate::models::{StatusResponse, ZpwServiceMap};

impl ZaloClient {
    /// Lists product catalogs (`/api/prodcatalog/catalog/list`).
    pub async fn list_catalogs(
        &self,
        version_list_catalog: i64,
        limit: i32,
        page: i32,
    ) -> Result<CatalogListResponse> {
        if limit <= 0 || page < 0 {
            return Err(ZaloError::InvalidArgument(
                "limit must be positive and page must be non-negative".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/catalog/list");
        let params = serde_json::json!({
            "version_list_catalog": version_list_catalog,
            "limit": limit,
            "last_product_id": -1,
            "page": page,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(CatalogListResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Creates a new product catalog (`/api/prodcatalog/catalog/create`).
    pub async fn create_catalog(&self, name: &str, photo: &str) -> Result<CatalogItem> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Catalog name cannot be empty".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/catalog/create");
        let params = serde_json::json!({
            "catalog_name": clean_name,
            "catalog_photo": photo.trim(),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_catalog_item_response(val)
    }

    /// Updates an existing product catalog (`/api/prodcatalog/catalog/update`).
    pub async fn update_catalog(
        &self,
        catalog_id: &str,
        name: &str,
        photo: &str,
    ) -> Result<CatalogItem> {
        let clean_id = catalog_id.trim();
        let clean_name = name.trim();
        if clean_id.is_empty() || clean_name.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "catalog_id and catalog name are required".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/catalog/update");
        let params = serde_json::json!({
            "catalog_id": clean_id,
            "catalog_name": clean_name,
            "catalog_photo": photo.trim(),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_catalog_item_response(val)
    }

    /// Deletes a product catalog by ID (`/api/prodcatalog/catalog/delete`).
    pub async fn delete_catalog(&self, catalog_id: &str) -> Result<StatusResponse> {
        let clean_id = catalog_id.trim();
        if clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "catalog_id cannot be empty".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/catalog/delete");
        let params = serde_json::json!({
            "catalog_id": clean_id,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Enables or disables the product catalog feature for this account (`/api/prodcatalog/catalog/register`).
    pub async fn register_catalog(&self, enable: bool) -> Result<StatusResponse> {
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/catalog/register");
        let params = serde_json::json!({
            "enable": if enable { 1 } else { 0 },
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Lists products within a catalog (`/api/prodcatalog/product/list`).
    pub async fn list_products(
        &self,
        catalog_id: &str,
        page: i32,
        last_product_id: &str,
        limit: i32,
    ) -> Result<ProductListResponse> {
        let clean_id = catalog_id.trim();
        if clean_id.is_empty() || page < 0 || limit <= 0 {
            return Err(ZaloError::InvalidArgument(
                "list_products requires non-empty catalog_id, page >= 0, and limit > 0".into(),
            ));
        }
        let cursor = match last_product_id.trim() {
            "" => "-1",
            other => other,
        };
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/product/list");
        let params = serde_json::json!({
            "catalog_id": clean_id,
            "limit": limit,
            "version_catalog": 0,
            "last_product_id": cursor,
            "page": page,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        let Some(parsed) = parse_value_if_json_str(val)? else {
            return Ok(ProductListResponse::default());
        };
        Ok(serde_json::from_value(parsed)?)
    }

    /// Creates a new product inside a catalog (`/api/prodcatalog/product/create`).
    pub async fn create_product(&self, input: CreateProductInput) -> Result<ProductItem> {
        let clean_catalog = input.catalog_id.trim();
        let clean_name = input.product_name.trim();
        if clean_catalog.is_empty() || clean_name.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "create_product requires non-empty catalog_id and product_name".into(),
            ));
        }
        let create_time = if input.create_time > 0 {
            input.create_time
        } else {
            Utc::now().timestamp_millis()
        };
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/product/create");
        let params = serde_json::json!({
            "create_time": create_time,
            "product_name": clean_name,
            "price": input.price.trim(),
            "description": input.description,
            "product_photos": input.product_photos,
            "catalog_id": clean_catalog,
            "currency_unit": input.currency_unit.trim(),
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_product_item_response(val)
    }

    /// Updates an existing catalog product (`/api/prodcatalog/product/update`).
    pub async fn update_product(&self, input: UpdateProductInput) -> Result<ProductItem> {
        let clean_pid = input.product_id.trim();
        let clean_catalog = input.catalog_id.trim();
        let clean_name = input.product_name.trim();
        if clean_pid.is_empty() || clean_catalog.is_empty() || clean_name.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "update_product requires non-empty product_id, catalog_id, and product_name".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/product/update");
        let params = serde_json::json!({
            "product_id": clean_pid,
            "product_name": clean_name,
            "price": input.price.trim(),
            "description": input.description,
            "product_photos": input.product_photos,
            "catalog_id": clean_catalog,
            "currency_unit": input.currency_unit.trim(),
            "create_time": input.create_time,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_product_item_response(val)
    }

    /// Deletes one or more products from a catalog (`/api/prodcatalog/product/mdelete`).
    pub async fn delete_products(
        &self,
        catalog_id: &str,
        product_ids: &[String],
    ) -> Result<StatusResponse> {
        let clean_catalog = catalog_id.trim();
        if clean_catalog.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "catalog_id cannot be empty".into(),
            ));
        }
        let cleaned_ids: Vec<&str> = product_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        if cleaned_ids.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "product_ids must contain at least one non-empty ID".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/product/mdelete");
        let params = serde_json::json!({
            "product_ids": cleaned_ids,
            "catalog_id": clean_catalog,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_status_response(val)
    }

    /// Deletes a single product from a catalog (`/api/prodcatalog/product/delete`).
    pub async fn delete_product_single(
        &self,
        catalog_id: &str,
        product_id: &str,
    ) -> Result<serde_json::Value> {
        let clean_catalog = catalog_id.trim();
        let clean_product = product_id.trim();
        if clean_catalog.is_empty() || clean_product.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "catalog_id and product_id cannot be empty".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/product/delete");
        let params = serde_json::json!({
            "product_id": clean_product,
            "catalog_id": clean_catalog,
        });
        self.post_encrypted_value(&url_str, &params, &[]).await
    }

    /// Fetches details for a single product (`/api/prodcatalog/product/view`).
    pub async fn get_product_info(&self, product_id: &str) -> Result<ProductItem> {
        let clean_id = product_id.trim();
        if clean_id.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "product_id cannot be empty".into(),
            ));
        }
        let base = ZpwServiceMap::pick(&self.service_map().catalog, "catalog")?;
        let url_str = format!("{base}/api/prodcatalog/product/view");
        let params = serde_json::json!({
            "product_id": clean_id,
        });
        let val = self.post_encrypted_value(&url_str, &params, &[]).await?;
        parse_product_item_response(val)
    }
}

fn parse_value_if_json_str(val: serde_json::Value) -> Result<Option<serde_json::Value>> {
    match val {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(ref s) => {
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

fn parse_status_response(val: serde_json::Value) -> Result<StatusResponse> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(StatusResponse::default());
    };
    Ok(serde_json::from_value(parsed)?)
}

fn parse_catalog_item_response(val: serde_json::Value) -> Result<CatalogItem> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(CatalogItem::default());
    };
    let outer_version = parsed
        .get("version_ls_catalog")
        .or_else(|| parsed.get("version_catalog"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let inner = parsed
        .get("item")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(parsed);
    let mut item: CatalogItem = serde_json::from_value(inner)?;
    if item.version_catalog == 0 && outer_version != 0 {
        item.version_catalog = outer_version;
    }
    Ok(item)
}

fn parse_product_item_response(val: serde_json::Value) -> Result<ProductItem> {
    let Some(parsed) = parse_value_if_json_str(val)? else {
        return Ok(ProductItem::default());
    };
    let inner = parsed
        .get("item")
        .filter(|v| v.is_object())
        .or_else(|| parsed.get("product_info").filter(|v| v.is_object()))
        .cloned()
        .unwrap_or(parsed);
    Ok(serde_json::from_value(inner)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::ZaloSession;
    use crate::crypto;
    use crate::models::{LoginInfo, ServerInfo};
    use crate::version::ApiVersionInfo;
    use base64::Engine as _;
    use percent_encoding::percent_decode_str;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn read_http_post_params(
        sock: &mut tokio::net::TcpStream,
        secret_key: &str,
    ) -> (String, serde_json::Value) {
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
        let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let path_query = header_str
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("")
            .to_string();
        let content_len = header_str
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
        while buf.len() < header_end + content_len {
            let n = sock.read(&mut tmp).await.unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
        }
        let body_str = String::from_utf8_lossy(&buf[header_end..header_end + content_len]);
        let enc_params = body_str
            .split('&')
            .find_map(|pair| pair.strip_prefix("params="))
            .unwrap_or("");
        let decoded_b64 = percent_decode_str(enc_params).decode_utf8().unwrap();
        let decrypted = crypto::decode_aes(secret_key, &decoded_b64).unwrap();
        let payload: serde_json::Value = serde_json::from_str(&decrypted).unwrap();
        (path_query, payload)
    }

    async fn write_encrypted_ok(
        sock: &mut tokio::net::TcpStream,
        secret_key: &str,
        data: serde_json::Value,
    ) {
        let inner = serde_json::json!({
            "error_code": 0,
            "error_message": "Successful.",
            "data": data,
        });
        let enc = crypto::encode_aes(secret_key, &inner.to_string()).unwrap();
        let outer = serde_json::json!({
            "error_code": 0,
            "error_message": "Successful.",
            "data": enc,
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

    #[tokio::test]
    async fn catalog_and_product_endpoints_roundtrip_over_http() {
        let key_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured);
        let key_srv = key_b64.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..10 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (path_q, body) = read_http_post_params(&mut sock, &key_srv).await;
                let path = path_q.split('?').next().unwrap_or("");
                cap_srv.lock().unwrap().push((path.to_string(), body.clone()));
                let reply = match path {
                    "/api/prodcatalog/catalog/list" => serde_json::json!({
                        "version": 11,
                        "has_more": false,
                        "items": [{
                            "id": 501,
                            "name": "Featured",
                            "catalog_photo": "https://cdn/cat.jpg",
                            "version": 3,
                            "isDefault": 1
                        }]
                    }),
                    "/api/prodcatalog/catalog/create" => serde_json::json!({
                        "version_ls_catalog": 12,
                        "item": {
                            "catalog_id": "502",
                            "catalog_name": "Summer",
                            "catalog_photo": "https://cdn/s.jpg"
                        }
                    }),
                    "/api/prodcatalog/catalog/update" => serde_json::json!({
                        "version_ls_catalog": 13,
                        "item": {
                            "id": "502",
                            "name": "Autumn",
                            "catalog_photo": "https://cdn/a.jpg",
                            "version": 2
                        }
                    }),
                    "/api/prodcatalog/catalog/delete"
                    | "/api/prodcatalog/catalog/register"
                    | "/api/prodcatalog/product/mdelete" => serde_json::json!({ "status": 0 }),
                    "/api/prodcatalog/product/list" => serde_json::json!({
                        "version": 21,
                        "has_more": true,
                        "items": [{
                            "product_id": "901",
                            "catalog_id": "502",
                            "product_name": "Hat",
                            "price": "120000",
                            "description": "Sun hat",
                            "product_photos": ["https://cdn/hat.jpg"],
                            "currency_unit": "₫",
                            "create_time": 1730000001
                        }]
                    }),
                    "/api/prodcatalog/product/create" => serde_json::json!({
                        "version_catalog": 22,
                        "version_ls_catalog": 14,
                        "item": {
                            "product_id": "902",
                            "catalog_id": "502",
                            "product_name": "Sunglasses",
                            "price": "250000",
                            "description": "UV",
                            "product_photos": ["https://cdn/g.jpg"],
                            "currency_unit": "₫",
                            "create_time": body["create_time"]
                        }
                    }),
                    "/api/prodcatalog/product/update" => serde_json::json!({
                        "item": {
                            "product_id": "902",
                            "catalog_id": "502",
                            "product_name": "Sunglasses Pro",
                            "price": "300000",
                            "description": "Polarized",
                            "product_photos": ["https://cdn/g2.jpg"],
                            "currency_unit": "₫",
                            "create_time": 1730000005
                        }
                    }),
                    "/api/prodcatalog/product/view" => serde_json::json!({
                        "product_id": "902",
                        "catalog_id": "502",
                        "product_name": "Sunglasses Pro",
                        "price": "300000",
                        "description": "Polarized",
                        "product_photos": ["https://cdn/g2.jpg"],
                        "currency_unit": "₫",
                        "create_time": 1730000005
                    }),
                    other => panic!("unexpected path: {other}"),
                };
                write_encrypted_ok(&mut sock, &key_srv, reply).await;
            }
        });

        let mut session = ZaloSession {
            uid: "10001".into(),
            imei: "imei-cat".into(),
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
        session.login_info.zpw_service_map_v3.catalog = vec![format!("http://{addr}")];
        let client = ZaloClient::from_session(session).unwrap();

        let listed = client.list_catalogs(0, 20, 0).await.unwrap();
        assert_eq!(listed.version_list_catalog, 11);
        assert_eq!(listed.items[0].catalog_id, "501");

        let created_cat = client
            .create_catalog("Summer", "https://cdn/s.jpg")
            .await
            .unwrap();
        assert_eq!(created_cat.catalog_id, "502");
        assert_eq!(created_cat.version_catalog, 12);

        let updated_cat = client
            .update_catalog("502", "Autumn", "https://cdn/a.jpg")
            .await
            .unwrap();
        assert_eq!(updated_cat.catalog_name, "Autumn");
        assert_eq!(updated_cat.version_catalog, 2);

        assert_eq!(client.delete_catalog("502").await.unwrap().status, 0);
        assert_eq!(client.register_catalog(true).await.unwrap().status, 0);

        let prods = client.list_products("502", 0, "", 50).await.unwrap();
        assert!(prods.has_more);
        assert_eq!(prods.items[0].product_id, "901");

        let created_prod = client
            .create_product(CreateProductInput {
                catalog_id: "502".into(),
                product_name: "Sunglasses".into(),
                price: "250000".into(),
                description: "UV".into(),
                product_photos: vec!["https://cdn/g.jpg".into()],
                currency_unit: "₫".into(),
                create_time: 1_730_000_005,
            })
            .await
            .unwrap();
        assert_eq!(created_prod.product_id, "902");

        let updated_prod = client
            .update_product(UpdateProductInput {
                product_id: "902".into(),
                catalog_id: "502".into(),
                product_name: "Sunglasses Pro".into(),
                price: "300000".into(),
                description: "Polarized".into(),
                product_photos: vec!["https://cdn/g2.jpg".into()],
                currency_unit: "₫".into(),
                create_time: 1_730_000_005,
            })
            .await
            .unwrap();
        assert_eq!(updated_prod.price, "300000");

        let viewed = client.get_product_info("902").await.unwrap();
        assert_eq!(viewed.product_name, "Sunglasses Pro");

        let del_prods = client
            .delete_products("502", &["901".into(), "902".into()])
            .await
            .unwrap();
        assert_eq!(del_prods.status, 0);

        assert!(client.create_catalog("   ", "").await.is_err());
        assert!(client.delete_products("502", &[]).await.is_err());
        assert!(client.list_products("502", -1, "-1", 20).await.is_err());

        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 10);
        assert_eq!(log[0].1["last_product_id"], -1);
        assert_eq!(log[4].1["enable"], 1);
        assert_eq!(log[5].1["last_product_id"], "-1");
        assert_eq!(log[9].1["product_ids"], serde_json::json!(["901", "902"]));

        srv.abort();
    }
}
