//! JSON-RPC over HTTP, for both CKB nodes and Bitcoin nodes.

use std::{thread::sleep, time::Duration};

use anyhow::{anyhow, bail, Context as _, Result};
use reqwest::{
    blocking::{Client, Response},
    StatusCode, Url,
};
use serde_json::{json, Value};

const MAX_ATTEMPTS: u32 = 5;

/// The limit of a request, including its response.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

pub trait Transport {
    /// The request fails if it takes longer than the timeout.
    fn call_within(&self, method: &str, params: Value, timeout: Duration) -> Result<Value>;

    fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_within(method, params, REQUEST_TIMEOUT)
    }
}

pub struct Http {
    client: Client,
    url: Url,
    /// The username and the password.
    auth: Option<(String, String)>,
}

fn client(url: &Url) -> Result<Client> {
    let mut builder = Client::builder().timeout(REQUEST_TIMEOUT);
    if matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) {
        builder = builder.no_proxy();
    }
    Ok(builder.build()?)
}

impl Http {
    pub fn new(url: Url, auth: Option<(String, String)>) -> Result<Self> {
        Ok(Self {
            client: client(&url)?,
            url,
            auth,
        })
    }
}

/// Returns a function which sends GET requests to the paths under the URL.
///
/// Public APIs could be unavailable for a while or limit the rate of requests, so try again in these
/// cases. The delay is doubled each time.
pub fn get(url: Url, first_delay: Duration) -> Result<impl Fn(&str) -> Result<String>> {
    let client = client(&url)?;
    let base = url.as_str().trim_end_matches('/').to_owned();
    Ok(move |path: &str| {
        let mut delay = first_delay;
        for _ in 1..MAX_ATTEMPTS {
            match client.get(format!("{base}/{path}")).send() {
                Ok(response) if !is_temporary(response.status()) => {
                    return read(response).with_context(|| format!("get {path}"));
                }
                _ => sleep(delay),
            }
            delay *= 2;
        }
        let response = client.get(format!("{base}/{path}")).send();
        response
            .map_err(Into::into)
            .and_then(read)
            .with_context(|| format!("get {path}: failed {MAX_ATTEMPTS} times"))
    })
}

fn is_temporary(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

fn read(response: Response) -> Result<String> {
    Ok(response.error_for_status()?.text()?)
}

impl Transport for Http {
    fn call_within(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let body = json!({ "id": 0, "jsonrpc": "2.0", "method": method, "params": params });
        let mut request = self
            .client
            .post(self.url.clone())
            .timeout(timeout.min(REQUEST_TIMEOUT))
            .json(&body);
        if let Some((username, password)) = &self.auth {
            request = request.basic_auth(username, Some(password));
        }
        let response = request.send().with_context(|| format!("call {method}"))?;
        // Bitcoin Core uses the HTTP status for RPC errors too, the details are in the body.
        let status = response.status();
        let mut body: Value = response
            .json()
            .map_err(|err| anyhow!("call {method}: HTTP status {status}: {err}"))?;
        if !body["error"].is_null() {
            bail!("call {method}: {}", body["error"]);
        }
        match body.get_mut("result") {
            Some(result) => Ok(result.take()),
            None => bail!("call {method}: HTTP status {status}, no result"),
        }
    }
}
