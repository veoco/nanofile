use reqwest::Client;

pub struct TestClient {
    client: Client,
    base_url: String,
}

/// Parameters for creating an encrypted repo with client-derived keys.
pub struct EncRepoCreate<'a> {
    pub name: &'a str,
    pub repo_id: &'a str,
    pub magic: &'a str,
    pub random_key: &'a str,
    pub enc_version: i32,
    /// Per-library random salt (required for enc_version 4).
    pub salt: Option<&'a str>,
}

impl TestClient {
    /// Create a test client that does NOT track cookies (default for API tests).
    pub fn new(base_url: &str) -> Self {
        Self {
            client: Client::builder().no_proxy().build().unwrap(),
            base_url: base_url.to_string(),
        }
    }

    /// Create a test client WITH cookie store enabled.
    /// This simulates a browser session: `Set-Cookie` responses are stored and
    /// automatically sent as `Cookie` headers on subsequent requests.
    /// Used for Web UI E2E tests (login → cookie → access protected pages).
    pub fn new_with_cookies(base_url: &str) -> Self {
        Self {
            client: Client::builder()
                .no_proxy()
                .cookie_store(true)
                .build()
                .unwrap(),
            base_url: base_url.to_string(),
        }
    }

    /// Create a test client for the Web UI: cookie store, no proxy, and no
    /// redirect following so a login's `302` stays visible to the assertion.
    ///
    /// Eighteen test files used to build this by hand (some without `no_proxy`),
    /// then repeat the login POST and the 302 assertion.
    pub fn new_ui_session(base_url: &str) -> Self {
        Self {
            client: Client::builder()
                .no_proxy()
                .cookie_store(true)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            base_url: base_url.to_string(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// Log in through the Web UI form and keep the session cookie.
    ///
    /// Returns the client (already carrying the cookie) after asserting the
    /// `302`; a failed login panics with the response body, which is what every
    /// hand-written helper ended up doing.
    pub async fn ui_login(base_url: &str, email: &str, password: &str) -> Self {
        let client = Self::new_ui_session(base_url);
        let resp = client
            .post_ui_form(
                "/accounts/login/",
                &[("email", email), ("password", password)],
            )
            .await;
        assert_eq!(
            resp.status(),
            302,
            "web login failed for {email}: {}",
            resp.text().await.unwrap_or_default()
        );
        client
    }

    /// Fetch a page and return its CSRF token, panicking when the marker is absent.
    pub async fn csrf_from(&self, path: &str) -> String {
        let html = self.get_ui(path).await.text().await.unwrap();
        csrf_token(&html).unwrap_or_else(|| panic!("no csrf_token hidden field on {path}"))
    }

    pub async fn get(&self, path: &str, token: Option<&str>) -> reqwest::Response {
        let mut req = self.client.get(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.send().await.unwrap()
    }

    /// Send a method with no body; used by the capability matrices, which only
    /// need to observe the credential guard before handler parsing.
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
    ) -> reqwest::Response {
        let method = reqwest::Method::from_bytes(method.as_bytes()).expect("valid method");
        let mut req = self.client.request(method, self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.send().await.unwrap()
    }

    pub async fn get_with_range(
        &self,
        path: &str,
        token: Option<&str>,
        range: &str,
    ) -> reqwest::Response {
        let mut req = self.client.get(self.url(path)).header("Range", range);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.send().await.unwrap()
    }

    pub async fn post_json(
        &self,
        path: &str,
        token: Option<&str>,
        body: &serde_json::Value,
    ) -> reqwest::Response {
        let mut req = self.client.post(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.json(body).send().await.unwrap()
    }

    pub async fn post_form(
        &self,
        path: &str,
        token: Option<&str>,
        fields: &[(&str, &str)],
    ) -> reqwest::Response {
        let mut req = self.client.post(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.form(fields).send().await.unwrap()
    }

    pub async fn post_bytes(
        &self,
        path: &str,
        token: Option<&str>,
        body: Vec<u8>,
    ) -> reqwest::Response {
        let mut req = self.client.post(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.body(body).send().await.unwrap()
    }

    pub async fn put_json(
        &self,
        path: &str,
        token: Option<&str>,
        body: &serde_json::Value,
    ) -> reqwest::Response {
        let mut req = self.client.put(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.json(body).send().await.unwrap()
    }

    pub async fn put_bytes(
        &self,
        path: &str,
        token: Option<&str>,
        body: Vec<u8>,
    ) -> reqwest::Response {
        let mut req = self.client.put(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.body(body).send().await.unwrap()
    }

    pub async fn put_form(
        &self,
        path: &str,
        token: Option<&str>,
        fields: &[(&str, &str)],
    ) -> reqwest::Response {
        let mut req = self.client.put(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.form(fields).send().await.unwrap()
    }

    pub async fn delete(&self, path: &str, token: Option<&str>) -> reqwest::Response {
        let mut req = self.client.delete(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.send().await.unwrap()
    }

    pub async fn delete_form(
        &self,
        path: &str,
        token: Option<&str>,
        fields: &[(&str, &str)],
    ) -> reqwest::Response {
        let mut req = self.client.delete(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.form(fields).send().await.unwrap()
    }

    pub async fn delete_json(
        &self,
        path: &str,
        token: Option<&str>,
        body: &serde_json::Value,
    ) -> reqwest::Response {
        let mut req = self.client.delete(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.json(body).send().await.unwrap()
    }

    /// GET request authenticated via Seafile-Repo-Token header (sync protocol).
    pub async fn get_sync(&self, path: &str, token: &str) -> reqwest::Response {
        self.client
            .get(self.url(path))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_sync_form(
        &self,
        path: &str,
        sync_token: &str,
        fields: &[(&str, &str)],
    ) -> reqwest::Response {
        self.client
            .post(self.url(path))
            .header("Seafile-Repo-Token", sync_token)
            .form(fields)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_sync_json(
        &self,
        path: &str,
        sync_token: &str,
        body: &serde_json::Value,
    ) -> reqwest::Response {
        self.client
            .post(self.url(path))
            .header("Seafile-Repo-Token", sync_token)
            .header("Content-Type", "application/json")
            .body(serde_json::to_vec(body).unwrap())
            .send()
            .await
            .unwrap()
    }

    /// POST with JSON body as raw bytes, NO Content-Type header.
    /// This matches how seaf-daemon sends POST requests via curl, which does
    /// not set Content-Type by default. Tests using this method verify that
    /// endpoints accept requests without a Content-Type header.
    pub async fn post_sync_raw(
        &self,
        path: &str,
        sync_token: &str,
        body: &serde_json::Value,
    ) -> reqwest::Response {
        self.client
            .post(self.url(path))
            .header("Seafile-Repo-Token", sync_token)
            .body(serde_json::to_vec(body).unwrap())
            .send()
            .await
            .unwrap()
    }

    pub async fn put_sync(&self, path: &str, sync_token: &str, body: Vec<u8>) -> reqwest::Response {
        self.client
            .put(self.url(path))
            .header("Seafile-Repo-Token", sync_token)
            .body(body)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_sync_bytes(
        &self,
        path: &str,
        sync_token: &str,
        body: Vec<u8>,
    ) -> reqwest::Response {
        self.client
            .post(self.url(path))
            .header("Seafile-Repo-Token", sync_token)
            .body(body)
            .send()
            .await
            .unwrap()
    }

    pub async fn login(&self, username: &str, password: &str) -> reqwest::Response {
        self.client
            .post(format!("{}/api2/auth-token/", self.base_url))
            .form(&[("username", username), ("password", password)])
            .send()
            .await
            .unwrap()
    }

    /// Login with JSON body (matching the JSON support added to the API).
    pub async fn login_json(&self, username: &str, password: &str) -> reqwest::Response {
        self.client
            .post(format!("{}/api2/auth-token/", self.base_url))
            .header("content-type", "application/json")
            .json(&serde_json::json!({
                "username": username,
                "password": password,
            }))
            .send()
            .await
            .unwrap()
    }

    /// Login with multipart/form-data body (matching seadroid's request format).
    pub async fn login_multipart(&self, username: &str, password: &str) -> reqwest::Response {
        let form = reqwest::multipart::Form::new()
            .text("username", username.to_string())
            .text("password", password.to_string())
            .text("platform", "android")
            .text("device_id", "test-device-123")
            .text("device_name", "Test Device")
            .text("client_version", "3.0.0");

        self.client
            .post(format!("{}/api2/auth-token/", self.base_url))
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    pub async fn login_with_otp(
        &self,
        username: &str,
        password: &str,
        otp: &str,
    ) -> reqwest::Response {
        self.client
            .post(format!("{}/api2/auth-token/", self.base_url))
            .form(&[("username", username), ("password", password)])
            .header("X-SEAFILE-OTP", otp)
            .send()
            .await
            .unwrap()
    }

    pub async fn login_with_otp_and_trust_device(
        &self,
        username: &str,
        password: &str,
        otp: &str,
    ) -> reqwest::Response {
        self.client
            .post(format!("{}/api2/auth-token/", self.base_url))
            .form(&[("username", username), ("password", password)])
            .header("X-SEAFILE-OTP", otp)
            .header("X-SEAFILE-2FA-TRUST-DEVICE", "1")
            .send()
            .await
            .unwrap()
    }

    pub async fn login_with_s2fa(
        &self,
        username: &str,
        password: &str,
        s2fa_token: &str,
    ) -> reqwest::Response {
        self.client
            .post(format!("{}/api2/auth-token/", self.base_url))
            .form(&[("username", username), ("password", password)])
            .header("X-SEAFILE-S2FA", s2fa_token)
            .send()
            .await
            .unwrap()
    }

    pub async fn ping(&self, token: &str) -> reqwest::Response {
        self.client
            .get(format!("{}/api2/auth/ping/", self.base_url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    pub async fn create_repo(&self, token: &str, name: &str) -> reqwest::Response {
        self.client
            .post(format!("{}/api2/repos/", self.base_url))
            .bearer_auth(token)
            .form(&serde_json::json!({"name": name}))
            .send()
            .await
            .unwrap()
    }

    /// POST /api2/repos/ with multipart body (Android client format).
    pub async fn create_repo_multipart(&self, token: &str, name: &str) -> reqwest::Response {
        let form = reqwest::multipart::Form::new().text("name", name.to_string());
        self.client
            .post(format!("{}/api2/repos/", self.base_url))
            .bearer_auth(token)
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    /// POST /api2/repos/ with multipart body, including description (Android client format).
    pub async fn create_repo_multipart_with_desc(
        &self,
        token: &str,
        name: &str,
        desc: &str,
    ) -> reqwest::Response {
        let form = reqwest::multipart::Form::new()
            .text("name", name.to_string())
            .text("desc", desc.to_string());
        self.client
            .post(format!("{}/api2/repos/", self.base_url))
            .bearer_auth(token)
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    /// POST /api2/repos/ with a bare `passwd` and no encryption material — the
    /// Android client's encrypted-library creation
    /// (`NewRepoViewModel.createNewRepo`), where the *server* generates
    /// `magic`/`random_key`/`salt`.
    pub async fn create_repo_multipart_with_passwd(
        &self,
        token: &str,
        name: &str,
        passwd: &str,
    ) -> reqwest::Response {
        let form = reqwest::multipart::Form::new()
            .text("name", name.to_string())
            .text("passwd", passwd.to_string());
        self.client
            .post(format!("{}/api2/repos/", self.base_url))
            .bearer_auth(token)
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    pub async fn list_repos(&self, token: &str) -> reqwest::Response {
        self.client
            .get(format!("{}/api2/repos/", self.base_url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_repo(&self, token: &str, repo_id: &str) -> reqwest::Response {
        self.client
            .get(format!("{}/api2/repos/{}/", self.base_url, repo_id))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    pub async fn delete_repo(&self, token: &str, repo_id: &str) -> reqwest::Response {
        self.client
            .delete(format!("{}/api2/repos/{}/", self.base_url, repo_id))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    pub async fn rename_repo(
        &self,
        token: &str,
        repo_id: &str,
        new_name: &str,
    ) -> reqwest::Response {
        self.client
            .post(format!(
                "{}/api2/repos/{}/?op=rename",
                self.base_url, repo_id
            ))
            .bearer_auth(token)
            .form(&serde_json::json!({"repo_name": new_name}))
            .send()
            .await
            .unwrap()
    }

    /// POST /api2/repos/{repo_id}/?op=rename with multipart body (Android
    /// client format — @Multipart + @PartMap with name="repo_name").
    pub async fn rename_repo_multipart(
        &self,
        token: &str,
        repo_id: &str,
        new_name: &str,
    ) -> reqwest::Response {
        let form = reqwest::multipart::Form::new().text("repo_name", new_name.to_string());
        self.client
            .post(format!(
                "{}/api2/repos/{}/?op=rename",
                self.base_url, repo_id
            ))
            .bearer_auth(token)
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    /// POST /api2/repos/{repo_id}/?op=update with a JSON body containing the
    /// repo name (server only accepts JSON for op=update).
    pub async fn update_repo(&self, token: &str, repo_id: &str, name: &str) -> reqwest::Response {
        self.client
            .post(format!(
                "{}/api2/repos/{}/?op=update",
                self.base_url, repo_id
            ))
            .bearer_auth(token)
            .json(&serde_json::json!({"repo_name": name}))
            .send()
            .await
            .unwrap()
    }

    pub async fn download_info(&self, token: &str, repo_id: &str) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/api2/repos/{}/download-info/",
                self.base_url, repo_id
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    pub async fn upload_file(
        &self,
        token: &str,
        repo_id: &str,
        parent_dir: &str,
        filename: &str,
        data: &[u8],
    ) -> reqwest::Response {
        let file_part = reqwest::multipart::Part::bytes(data.to_vec())
            .file_name(filename.to_string())
            .mime_str("application/octet-stream")
            .unwrap();

        let form = reqwest::multipart::Form::new()
            .part("file", file_part)
            .text("parent_dir", parent_dir.to_string())
            .text("replace", "1".to_string());

        self.client
            .post(format!("{}/api2/repos/{}/file/", self.base_url, repo_id))
            .bearer_auth(token)
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    /// POST one `Content-Range` chunk to a server-returned upload URL.
    /// The first chunk of a resumable upload is what reserves the declared
    /// total size against the user's quota (`temp_upload_ttl_hours` cleanup
    /// releases it later if the client never finishes), so tests need to drive
    /// that step directly instead of going through the whole file.
    pub async fn post_upload_chunk(
        &self,
        upload_url: &str,
        parent_dir: &str,
        filename: &str,
        chunk: &[u8],
        start: u64,
        total_size: u64,
    ) -> reqwest::Response {
        let file_part = reqwest::multipart::Part::bytes(chunk.to_vec())
            .file_name(filename.to_string())
            .mime_str("application/octet-stream")
            .unwrap();
        let end = start + chunk.len() as u64 - 1;
        let form = reqwest::multipart::Form::new()
            .part("file", file_part)
            .text("parent_dir", parent_dir.to_string());
        self.client
            .post(upload_url)
            .header("Content-Range", format!("bytes {start}-{end}/{total_size}"))
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    pub async fn upload_file_with_replace(
        &self,
        token: &str,
        repo_id: &str,
        parent_dir: &str,
        filename: &str,
        data: &[u8],
        replace: bool,
    ) -> reqwest::Response {
        let file_part = reqwest::multipart::Part::bytes(data.to_vec())
            .file_name(filename.to_string())
            .mime_str("application/octet-stream")
            .unwrap();

        let form = reqwest::multipart::Form::new()
            .part("file", file_part)
            .text("parent_dir", parent_dir.to_string())
            .text(
                "replace",
                if replace {
                    "1".to_string()
                } else {
                    "0".to_string()
                },
            );

        self.client
            .post(format!("{}/api2/repos/{}/file/", self.base_url, repo_id))
            .bearer_auth(token)
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    /// Step A of the download flow: the token URL that serves the raw bytes.
    /// This endpoint only reads the file object, so it answers for a file whose
    /// blocks are not servable — which is what the layout tests rely on.
    async fn download_url(&self, token: &str, repo_id: &str, path: &str) -> String {
        let link_resp = self
            .client
            .get(format!(
                "{}/api2/repos/{}/file/?p={}&reuse=0",
                self.base_url, repo_id, path
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert!(link_resp.status().is_success(), "get download link failed");
        let url_str: String = link_resp.json().await.unwrap_or_default();
        assert!(
            url_str.starts_with("http"),
            "download URL should start with http, got: {url_str}"
        );
        url_str
    }

    pub async fn download_file(&self, token: &str, repo_id: &str, path: &str) -> reqwest::Response {
        let url_str = self.download_url(token, repo_id, path).await;
        self.client.get(&url_str).send().await.unwrap()
    }

    /// The same download, for a caller that has to see a transport error.
    /// A response whose body the server abandons mid-stream ends when that
    /// connection is reset, and on macOS the reset also drops the head the
    /// client had already received: the truncation then surfaces as a transport
    /// error here instead of as a short body. A case that asserts the bytes are
    /// *not* served needs both halves of that answer.
    pub async fn try_download_file(
        &self,
        token: &str,
        repo_id: &str,
        path: &str,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let url_str = self.download_url(token, repo_id, path).await;
        self.client.get(&url_str).send().await
    }

    pub async fn list_dir(&self, token: &str, repo_id: &str, path: &str) -> reqwest::Response {
        self.list_dir_with_params(token, repo_id, path, None, None)
            .await
    }

    pub async fn list_dir_with_params(
        &self,
        token: &str,
        repo_id: &str,
        path: &str,
        recursive: Option<&str>,
        t: Option<&str>,
    ) -> reqwest::Response {
        let mut url = format!("{}/api2/repos/{}/dir/?p={}", self.base_url, repo_id, path);
        if let Some(r) = recursive {
            url.push_str(&format!("&recursive={}", r));
        }
        if let Some(ty) = t {
            url.push_str(&format!("&t={}", ty));
        }
        self.client
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    pub async fn create_dir(&self, token: &str, repo_id: &str, path: &str) -> reqwest::Response {
        self.client
            .post(format!("{}/api2/repos/{}/dir/", self.base_url, repo_id))
            .bearer_auth(token)
            .json(&serde_json::json!({"p": path}))
            .send()
            .await
            .unwrap()
    }

    /// POST /api2/repos/{repo_id}/dir/?p={path} with multipart body
    /// `operation=mkdir` (mimicking seadroid AlbumScanHelper.mkdirRemote).
    pub async fn create_dir_multipart(
        &self,
        token: &str,
        repo_id: &str,
        path: &str,
    ) -> reqwest::Response {
        let form = reqwest::multipart::Form::new()
            .text("operation", "mkdir")
            .text("create_parents", "true");
        self.client
            .post(format!(
                "{}/api2/repos/{}/dir/?p={}",
                self.base_url, repo_id, path
            ))
            .bearer_auth(token)
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_ui(&self, path: &str) -> reqwest::Response {
        self.client.get(self.url(path)).send().await.unwrap()
    }

    pub async fn post_ui_form(&self, path: &str, fields: &[(&str, &str)]) -> reqwest::Response {
        self.client
            .post(self.url(path))
            .form(fields)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_ui_multipart(
        &self,
        path: &str,
        form: reqwest::multipart::Form,
    ) -> reqwest::Response {
        self.client
            .post(self.url(path))
            .multipart(form)
            .send()
            .await
            .unwrap()
    }

    pub async fn post_multipart(
        &self,
        path: &str,
        token: Option<&str>,
        form: reqwest::multipart::Form,
    ) -> reqwest::Response {
        self.try_post_multipart(path, token, form).await.unwrap()
    }

    /// The same POST, for a caller that has to see a transport error: see
    /// [`response_or_early_close`] for what a refused upload does to the send.
    pub async fn try_post_multipart(
        &self,
        path: &str,
        token: Option<&str>,
        form: reqwest::multipart::Form,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let mut req = self.client.post(self.url(path));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.multipart(form).send().await
    }

    pub async fn protocol_version(&self) -> reqwest::Response {
        self.client
            .get(format!("{}/seafhttp/protocol-version", self.base_url))
            .send()
            .await
            .unwrap()
    }

    pub async fn head_commits_multi(&self, repo_ids: &[&str]) -> reqwest::Response {
        self.client
            .post(format!(
                "{}/seafhttp/repo/head-commits-multi/",
                self.base_url
            ))
            .json(&repo_ids)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_head_commit(&self, token: &str, repo_id: &str) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/seafhttp/repo/{}/commit/HEAD",
                self.base_url, repo_id
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_commit(
        &self,
        token: &str,
        repo_id: &str,
        commit_id: &str,
    ) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/seafhttp/repo/{}/commit/{}",
                self.base_url, repo_id, commit_id
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn put_commit(
        &self,
        token: &str,
        repo_id: &str,
        commit_id: &str,
        data: Vec<u8>,
    ) -> reqwest::Response {
        self.client
            .put(format!(
                "{}/seafhttp/repo/{}/commit/{}",
                self.base_url, repo_id, commit_id
            ))
            .header("Seafile-Repo-Token", token)
            .body(data)
            .send()
            .await
            .unwrap()
    }

    pub async fn update_branch(&self, token: &str, repo_id: &str, head: &str) -> reqwest::Response {
        self.client
            .put(format!(
                "{}/seafhttp/repo/{}/commit/HEAD?head={}",
                self.base_url, repo_id, head
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn fs_id_list(
        &self,
        token: &str,
        repo_id: &str,
        server_head: &str,
    ) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/seafhttp/repo/{}/fs-id-list/?server-head={}",
                self.base_url, repo_id, server_head
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn fs_id_list_with_client(
        &self,
        token: &str,
        repo_id: &str,
        server_head: &str,
        client_head: &str,
    ) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/seafhttp/repo/{}/fs-id-list/?server-head={}&client-head={}",
                self.base_url, repo_id, server_head, client_head
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn fs_id_list_with_dir_only(
        &self,
        token: &str,
        repo_id: &str,
        server_head: &str,
        dir_only: &str,
    ) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/seafhttp/repo/{}/fs-id-list/?server-head={}&dir-only={}",
                self.base_url, repo_id, server_head, dir_only
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn fs_id_list_with_client_and_dir_only(
        &self,
        token: &str,
        repo_id: &str,
        server_head: &str,
        client_head: &str,
        dir_only: &str,
    ) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/seafhttp/repo/{}/fs-id-list/?server-head={}&client-head={}&dir-only={}",
                self.base_url, repo_id, server_head, client_head, dir_only
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn pack_fs(&self, token: &str, repo_id: &str, fs_ids: &[&str]) -> reqwest::Response {
        self.client
            .post(format!(
                "{}/seafhttp/repo/{}/pack-fs/",
                self.base_url, repo_id
            ))
            .header("Seafile-Repo-Token", token)
            .json(&fs_ids)
            .send()
            .await
            .unwrap()
    }

    pub async fn check_fs(&self, token: &str, repo_id: &str, fs_ids: &[&str]) -> reqwest::Response {
        self.client
            .post(format!(
                "{}/seafhttp/repo/{}/check-fs/",
                self.base_url, repo_id
            ))
            .header("Seafile-Repo-Token", token)
            .json(&fs_ids)
            .send()
            .await
            .unwrap()
    }

    pub async fn recv_fs(&self, token: &str, repo_id: &str, data: Vec<u8>) -> reqwest::Response {
        self.client
            .post(format!(
                "{}/seafhttp/repo/{}/recv-fs/",
                self.base_url, repo_id
            ))
            .header("Seafile-Repo-Token", token)
            .body(data)
            .send()
            .await
            .unwrap()
    }

    pub async fn check_blocks(
        &self,
        token: &str,
        repo_id: &str,
        block_ids: &[&str],
    ) -> reqwest::Response {
        self.client
            .post(format!(
                "{}/seafhttp/repo/{}/check-blocks/",
                self.base_url, repo_id
            ))
            .header("Seafile-Repo-Token", token)
            .json(&block_ids)
            .send()
            .await
            .unwrap()
    }

    pub async fn get_block(&self, token: &str, repo_id: &str, block_id: &str) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/seafhttp/repo/{}/block/{}",
                self.base_url, repo_id, block_id
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn put_block(
        &self,
        token: &str,
        repo_id: &str,
        block_id: &str,
        data: Vec<u8>,
    ) -> reqwest::Response {
        self.client
            .put(format!(
                "{}/seafhttp/repo/{}/block/{}",
                self.base_url, repo_id, block_id
            ))
            .header("Seafile-Repo-Token", token)
            .body(data)
            .send()
            .await
            .unwrap()
    }

    pub async fn block_map(&self, token: &str, repo_id: &str, file_id: &str) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/seafhttp/repo/{}/block-map/{}",
                self.base_url, repo_id, file_id
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn permission_check(
        &self,
        token: &str,
        repo_id: &str,
        op: &str,
    ) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/seafhttp/repo/{}/permission-check/?op={}",
                self.base_url, repo_id, op
            ))
            .header("Seafile-Repo-Token", token)
            .send()
            .await
            .unwrap()
    }

    pub async fn batch_delete(
        &self,
        token: &str,
        repo_id: &str,
        parent_dir: &str,
        file_names: &[&str],
    ) -> reqwest::Response {
        let file_names_str = file_names.join(":");
        self.client
            .post(format!(
                "{}/api2/repos/{}/fileops/delete/?p={}",
                self.base_url, repo_id, parent_dir
            ))
            .bearer_auth(token)
            .form(&[("file_names", file_names_str.as_str())])
            .send()
            .await
            .unwrap()
    }

    pub async fn batch_delete_with_dir(
        &self,
        token: &str,
        repo_id: &str,
        parent_dir: &str,
        file_names: &[&str],
    ) -> reqwest::Response {
        let file_names_str = file_names.join(":");
        self.client
            .post(format!(
                "{}/api2/repos/{}/fileops/delete/?p={}&reloaddir=true",
                self.base_url, repo_id, parent_dir
            ))
            .bearer_auth(token)
            .form(&[("file_names", file_names_str.as_str())])
            .send()
            .await
            .unwrap()
    }

    pub async fn batch_copy(
        &self,
        token: &str,
        repo_id: &str,
        parent_dir: &str,
        file_names: &[&str],
        dst_repo: &str,
        dst_dir: &str,
    ) -> reqwest::Response {
        let file_names_str = file_names.join(":");
        self.client
            .post(format!(
                "{}/api2/repos/{}/fileops/copy/?p={}",
                self.base_url, repo_id, parent_dir
            ))
            .bearer_auth(token)
            .form(&[
                ("file_names", file_names_str.as_str()),
                ("dst_repo", dst_repo),
                ("dst_dir", dst_dir),
            ])
            .send()
            .await
            .unwrap()
    }

    pub async fn batch_move(
        &self,
        token: &str,
        repo_id: &str,
        parent_dir: &str,
        file_names: &[&str],
        dst_repo: &str,
        dst_dir: &str,
    ) -> reqwest::Response {
        let file_names_str = file_names.join(":");
        self.client
            .post(format!(
                "{}/api2/repos/{}/fileops/move/?p={}",
                self.base_url, repo_id, parent_dir
            ))
            .bearer_auth(token)
            .form(&[
                ("file_names", file_names_str.as_str()),
                ("dst_repo", dst_repo),
                ("dst_dir", dst_dir),
            ])
            .send()
            .await
            .unwrap()
    }

    /// POST /api/v2.1/repos/async-batch-copy-item/
    /// Starts an async batch copy and returns the response (containing task_id).
    pub async fn async_batch_copy(
        &self,
        token: &str,
        src_repo_id: &str,
        src_parent_dir: &str,
        src_dirents: &[&str],
        dst_repo_id: &str,
        dst_parent_dir: &str,
    ) -> reqwest::Response {
        self.client
            .post(format!(
                "{}/api/v2.1/repos/async-batch-copy-item/",
                self.base_url
            ))
            .bearer_auth(token)
            .json(&serde_json::json!({
                "src_repo_id": src_repo_id,
                "src_parent_dir": src_parent_dir,
                "src_dirents": src_dirents,
                "dst_repo_id": dst_repo_id,
                "dst_parent_dir": dst_parent_dir,
            }))
            .send()
            .await
            .unwrap()
    }

    /// POST /api/v2.1/repos/async-batch-move-item/
    /// Starts an async batch move and returns the response (containing task_id).
    pub async fn async_batch_move(
        &self,
        token: &str,
        src_repo_id: &str,
        src_parent_dir: &str,
        src_dirents: &[&str],
        dst_repo_id: &str,
        dst_parent_dir: &str,
    ) -> reqwest::Response {
        self.client
            .post(format!(
                "{}/api/v2.1/repos/async-batch-move-item/",
                self.base_url
            ))
            .bearer_auth(token)
            .json(&serde_json::json!({
                "src_repo_id": src_repo_id,
                "src_parent_dir": src_parent_dir,
                "src_dirents": src_dirents,
                "dst_repo_id": dst_repo_id,
                "dst_parent_dir": dst_parent_dir,
            }))
            .send()
            .await
            .unwrap()
    }

    /// GET /api/v2.1/query-copy-move-progress/?task_id=
    /// Poll the progress of an async copy/move task.
    pub async fn query_copy_move_progress(&self, token: &str, task_id: &str) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/api/v2.1/query-copy-move-progress/?task_id={}",
                self.base_url, task_id
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    /// POST a multipart form to an arbitrary URL (for upload-blks API calls).
    pub async fn post_multipart_url(
        &self,
        url: &str,
        form: reqwest::multipart::Form,
    ) -> reqwest::Response {
        self.try_post_multipart_url(url, form).await.unwrap()
    }

    /// The same POST, for a caller that has to see a transport error: see
    /// [`response_or_early_close`] for what a refused upload does to the send.
    pub async fn try_post_multipart_url(
        &self,
        url: &str,
        form: reqwest::multipart::Form,
    ) -> Result<reqwest::Response, reqwest::Error> {
        self.client.post(url).multipart(form).send().await
    }

    /// GET /api2/repos/{repo_id}/upload-blks-link/
    pub async fn upload_blks_link(&self, token: &str, repo_id: &str) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/api2/repos/{}/upload-blks-link/",
                self.base_url, repo_id
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    /// GET /api2/repos/{repo_id}/update-blks-link/
    pub async fn update_blks_link(&self, token: &str, repo_id: &str) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/api2/repos/{}/update-blks-link/",
                self.base_url, repo_id
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    /// GET /api/v2.1/repos/{repo_id}/file-uploaded-bytes/
    pub async fn file_uploaded_bytes(
        &self,
        token: &str,
        repo_id: &str,
        file_name: &str,
        parent_dir: &str,
    ) -> reqwest::Response {
        self.client
            .get(format!(
                "{}/api/v2.1/repos/{}/file-uploaded-bytes/?file_name={}&parent_dir={}",
                self.base_url, repo_id, file_name, parent_dir
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    pub async fn star_item(&self, token: &str, repo_id: &str, path: &str) -> reqwest::Response {
        self.post_json(
            "/api/v2.1/starred-items/",
            Some(token),
            &serde_json::json!({"repo_id": repo_id, "path": path}),
        )
        .await
    }

    pub async fn unstar_item(&self, token: &str, repo_id: &str, path: &str) -> reqwest::Response {
        let encoded: String = path
            .chars()
            .map(|c| match c {
                '/' => "%2F".to_string(),
                '?' => "%3F".to_string(),
                '#' => "%23".to_string(),
                _ => c.to_string(),
            })
            .collect();
        self.delete(
            &format!(
                "/api/v2.1/starred-items/?repo_id={}&path={}",
                repo_id, encoded
            ),
            Some(token),
        )
        .await
    }

    pub async fn list_starred(&self, token: &str) -> reqwest::Response {
        self.get("/api/v2.1/starred-items/", Some(token)).await
    }

    pub async fn get_activities(&self, token: &str, page: u32, per_page: u32) -> reqwest::Response {
        self.get(
            &format!("/api/v2.1/activities/?page={}&per_page={}", page, per_page),
            Some(token),
        )
        .await
    }

    /// Rename a file through Seafile's overloaded file endpoint:
    /// `POST /api2/repos/{repo_id}/file/?p=…` with `operation=rename`.
    pub async fn rename_file(
        &self,
        token: &str,
        repo_id: &str,
        path: &str,
        new_name: &str,
    ) -> reqwest::Response {
        let encoded =
            percent_encoding::utf8_percent_encode(path, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        self.post_form(
            &format!("/api2/repos/{repo_id}/file/?p={encoded}"),
            Some(token),
            &[("operation", "rename"), ("newname", new_name)],
        )
        .await
    }

    /// Move a file through Seafile's overloaded file endpoint:
    /// `POST /api2/repos/{repo_id}/file/?p=…` with `operation=move`.
    pub async fn move_file(
        &self,
        token: &str,
        src_repo: &str,
        path: &str,
        dst_repo: &str,
        dst_dir: &str,
    ) -> reqwest::Response {
        let encoded =
            percent_encoding::utf8_percent_encode(path, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        self.post_form(
            &format!("/api2/repos/{src_repo}/file/?p={encoded}"),
            Some(token),
            &[
                ("operation", "move"),
                ("dst_repo", dst_repo),
                ("dst_dir", dst_dir),
            ],
        )
        .await
    }

    /// POST /api2/repos/ with client-side encryption params (enc_version 2,
    /// no per-library salt).
    pub async fn create_encrypted_repo(
        &self,
        token: &str,
        name: &str,
        repo_id: &str,
        magic: &str,
        random_key: &str,
        enc_version: i32,
    ) -> reqwest::Response {
        self.create_encrypted_repo_with_params(
            token,
            &EncRepoCreate {
                name,
                repo_id,
                magic,
                random_key,
                enc_version,
                salt: None,
            },
        )
        .await
    }

    /// POST /api2/repos/ with the full client-side encryption params, including
    /// the per-library `salt` that enc_version 4 clients generate (and which the
    /// server must store for the library to stay decryptable).
    pub async fn create_encrypted_repo_with_params(
        &self,
        token: &str,
        params: &EncRepoCreate<'_>,
    ) -> reqwest::Response {
        let mut form = vec![
            ("name", params.name.to_string()),
            ("repo_id", params.repo_id.to_string()),
            ("encrypted", "1".to_string()),
            ("enc_version", params.enc_version.to_string()),
            ("magic", params.magic.to_string()),
            ("random_key", params.random_key.to_string()),
        ];
        if let Some(salt) = params.salt {
            form.push(("salt", salt.to_string()));
        }
        let form: Vec<(&str, String)> = form;
        self.client
            .post(format!("{}/api2/repos/", self.base_url))
            .bearer_auth(token)
            .form(&form)
            .send()
            .await
            .unwrap()
    }

    /// POST /api2/repos/ creating an encrypted repo (enc_version 2) whose magic
    /// and random_key are derived server-side-test from the password.
    pub async fn create_encrypted_repo_with_password(
        &self,
        token: &str,
        name: &str,
        password: &str,
    ) -> reqwest::Response {
        let repo_id = uuid::Uuid::new_v4().to_string();
        let magic = infra::crypto::key_derivation::generate_magic(&repo_id, password, 2, "")
            .expect("v2 magic derivation cannot fail");
        let random_key =
            infra::crypto::key_derivation::generate_random_key_for_repo(password, 2, "")
                .expect("v2 random_key derivation cannot fail");
        self.create_encrypted_repo(token, name, &repo_id, &magic, &random_key, 2)
            .await
    }

    pub async fn set_repo_password_v21(
        &self,
        token: &str,
        repo_id: &str,
        password: &str,
    ) -> reqwest::Response {
        self.post_json(
            &format!("/api/v2.1/repos/{repo_id}/set-password/"),
            Some(token),
            &serde_json::json!({"password": password}),
        )
        .await
    }

    pub async fn set_repo_password_v2(
        &self,
        token: &str,
        repo_id: &str,
        password: &str,
    ) -> reqwest::Response {
        self.post_form(
            &format!("/api2/repos/{repo_id}/?op=setpassword"),
            Some(token),
            &[("password", password)],
        )
        .await
    }

    pub async fn check_repo_password_v2(
        &self,
        token: &str,
        repo_id: &str,
        magic: &str,
    ) -> reqwest::Response {
        self.post_form(
            &format!("/api2/repos/{repo_id}/?op=checkpassword"),
            Some(token),
            &[("magic", magic)],
        )
        .await
    }

    pub async fn change_repo_password(
        &self,
        token: &str,
        repo_id: &str,
        old_password: &str,
        new_password: &str,
    ) -> reqwest::Response {
        self.put_json(
            &format!("/api/v2.1/repos/{repo_id}/set-password/?operation=change-password"),
            Some(token),
            &serde_json::json!({
                "old_password": old_password,
                "new_password": new_password,
            }),
        )
        .await
    }

    pub async fn zip_task(
        &self,
        token: &str,
        repo_id: &str,
        parent_dir: &str,
        dirents: &[&str],
    ) -> reqwest::Response {
        self.post_json(
            &format!("/api/v2.1/repos/{repo_id}/zip-task/"),
            Some(token),
            &serde_json::json!({
                "parent_dir": parent_dir,
                "dirents": dirents,
            }),
        )
        .await
    }

    pub async fn zip_download(&self, token: &str) -> reqwest::Response {
        self.client
            .get(self.url(&format!("/zip/{token}")))
            .send()
            .await
            .unwrap()
    }
}

/// A server may answer an oversized body and close the connection while the
/// client is still writing it; `send()` then fails at the socket instead of
/// returning the response (an aborted connection on some platforms). A case that
/// asserts *why* a body was refused has to treat both as the same answer.
///
/// `None` is that early close. A connect error or a timeout is not: the first
/// means the server never came up, the second that it stopped answering.
pub fn response_or_early_close(
    result: Result<reqwest::Response, reqwest::Error>,
) -> Option<reqwest::Response> {
    match result {
        Ok(response) => Some(response),
        Err(error) => {
            assert!(
                error.is_request() && !error.is_timeout(),
                "the request must fail at the socket: {error}"
            );
            eprintln!("the connection closed before the body was read; treating it as the refusal");
            None
        }
    }
}

/// The hidden field every rendered web form carries; the browser posts its value
/// back as the `csrf_token` form field.
pub const CSRF_MARKER: &str = "name=\"csrf_token\" value=\"";

/// Extract the CSRF token from a rendered page, or `None` when the form is absent.
pub fn csrf_token(html: &str) -> Option<String> {
    html.split(CSRF_MARKER)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}
