use aria2_core::selector::param_expander;
use base64::prelude::*;
use eframe::wgpu::hal::noop::adapter_info;
use egui::WidgetType::Label;
use image::imageops::replace;
use regex::{Regex, RegexBuilder};
use reqwest::{Client, Response, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap, error::Error, fs::OpenOptions, io::BufWriter, sync::{Arc, Mutex}, time::{Duration, Instant},
};

use cbc::cipher::{BlockModeDecrypt, KeyIvInit};
use scraper::{Html, Selector};

use url::Url;

use crate::{AudioLink, Cached, DEFAULT_AGENT, Subtitles, clean_string};

const DEFAULT_ANIKOTO_API: &str = "https://anikoto.cz";
const DEFAULT_CIPHERS: &str = "ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-RSA-AES256-GCM-SHA384:ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-RSA-CHACHA20-POLY1305";
const DEFAULT_TLS_CIPHERS: &str =
    "TLS_AES_128_GCM_SHA256:TLS_AES_256_GCM_SHA384:TLS_CHACHA20_POLY1305_SHA256";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AniKotoId {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anikoto_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episodes: Option<Vec<AniKotoEpisode>>,
    
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AniKotoEpisode {
    pub data_num: String,
    pub data_id: String,
    pub sub: String,
    pub dub: String,
    pub token: String
}

#[derive(Clone, Debug, Default)]
pub struct AniKotoLinks {
    pub streams: Option<Vec<AniKotoServerLink>>,
    pub subs: Option<Vec<Subtitles>>
}



#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct AniKotoEpisodeLink {
    pub label: String,
    pub token:String,
}

#[derive(Debug, Default)]
struct AnikotoDecoder{
    key: String,
    iv: String,
    secret: String,
    ttl: u64
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct AniKotoServerLink {
    pub name: String,
    pub resolutions: Vec<AniKotoStreamLink>,
    pub audio: Option<Vec<AudioLink>>
}


#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct AniKotoStreamLink {
    pub resolution: String,
    pub headers: AniKotoStreamHeaders,
    pub url: String,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct AniKotoAudioLink {
    pub default: bool,
    pub name: String,
    pub lang: String,
    pub url: String,
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct AniKotoStreamHeaders{
    pub referrer: String,
    pub origin: String,
}



#[derive(Clone, Debug)]
pub struct AniKotoClientBuilder {
    anikoto_api: String,
    user_agent: String,
    timeout: Duration,
}

impl Default for AniKotoClientBuilder {
    fn default() -> Self {
        Self {
            anikoto_api: DEFAULT_ANIKOTO_API.into(),
            user_agent: DEFAULT_AGENT.into(),
            timeout: Duration::from_secs(12),
        }
    }
}

impl AniKotoClientBuilder {
    pub fn anikoto_api(mut self, value: impl Into<String>) -> Self {
        self.anikoto_api = value.into();
        self
    }

    pub fn timeout(mut self, value: Duration) -> Self {
        self.timeout = value;
        self
    }

    pub fn build(self) -> Result<AniKotoClient, Box<dyn Error>> {
        let http = Client::builder()
            .timeout(self.timeout)
            .user_agent(&self.user_agent)
            .cookie_store(true)
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()?;
        Ok(AniKotoClient {
            inner: Arc::new(Inner {
                http,
                anikoto_api: self.anikoto_api.trim_end_matches('/').into(),
                user_agent: self.user_agent,
                searches: Mutex::new(BTreeMap::new()),
                series: Mutex::new(BTreeMap::new()),
            }),
        })
    }
}

struct Inner {
    http: Client,
    anikoto_api: String,
    user_agent: String,
    searches: Mutex<BTreeMap<String, Cached<Vec<Value>>>>,
    series: Mutex<BTreeMap<String, Cached<Vec<Value>>>>,
}

#[derive(Clone)]
pub struct AniKotoClient {
    inner: Arc<Inner>,
}

impl AniKotoClient {
    pub fn builder() -> AniKotoClientBuilder {
        AniKotoClientBuilder::default()
    }

    pub fn new() -> Result<AniKotoClient, Box<dyn Error>> {
        Self::builder().build()
    }

    pub async fn search(&self, query: &str) -> Result<Vec<AniKotoId>, Box<dyn Error>> {
        let title = query;    
        let query = query.trim().replace(" ", "+").to_lowercase();
        let search_url = format!("{}/filter?keyword={}", self.inner.anikoto_api, query);
        ////dbg!(&search_url);
        let response = self
            .inner
            .http
            .get(search_url)
            .send()
            .await?
            .text()
            .await?
            .replace("\n", " ");
        
        let mut results = vec![];
        //let mut show_season = vec![];
        // let content_before_sidebar = match response.as_str().find("id=\"main-sidebar\"") {
        //     Some(index) => &response[..index],
        //     None => &response,
        // };
        let single_line = response.replace("\n", " "); //Flatten response
        let structed_lines = single_line.replace(
            "<div class=\"info\">",
            "\n<div class=\"info\">",
        ); //Structure text at film detail divs
        
        #[cfg(debug_assertions)]
        std::fs::write("./response.txt", &structed_lines);

        let data_jp_regex = Regex::new(
            r#"href="https:\/\/anikoto.cz\/watch\/([a-zA-Z0-9-]+)\/ep-1" data-jp="([a-zA-Z0-9-,!@#$%^&*() ]+)""#,
        )?;

        for line in structed_lines.lines() {
            if let Some(caps) = data_jp_regex.captures(line) {
                //let split_pos = caps[1].char_indices().nth_back(4).unwrap().0;
                let anime_id = &caps[1];
                let anime_title = &caps[2];

                
                let test_anime_title = clean_string(anime_title).to_lowercase();
                let test_title = clean_string(&title).to_lowercase();
                                
                dbg!(&test_title);
                dbg!(&test_anime_title);
                if test_anime_title.contains("uncensored"){
                    if test_anime_title.replace("uncensored", "") == test_title{
                        let episodes = self.get_episodes(&anime_id).await?;
                        let show_id = AniKotoId {
                            anikoto_id: Some(anime_id.to_string()),
                            title: Some(anime_title.to_string()),
                            episodes,
                        };
                        results.push(show_id);    
                    }    
                } else {
                    if test_anime_title == test_title{
                        let episodes = self.get_episodes(&anime_id).await?;
                        let show_id = AniKotoId {
                            anikoto_id: Some(anime_id.to_string()),
                            title: Some(anime_title.to_string()),

                            episodes,
                        };
                        results.push(show_id);    
                    }       
                }
                if test_anime_title.contains("season") && test_anime_title.contains(&test_title){
                    let episodes = self.get_episodes(&anime_id).await?;
                    let show_id = AniKotoId {
                        anikoto_id: Some(anime_id.to_string()),
                        title: Some(anime_title.to_string()),
                        episodes,
                    };
                    results.push(show_id);  
                }
                //dbg!(&show_season);
                    
            };
        }
        Ok(results)
    }

    pub async fn get_episodes(
        &self,
        id: &str,
    ) -> Result<Option<Vec<AniKotoEpisode>>, Box<dyn Error>> {
        // let search_id = id.split('-').last().unwrap_or(id);
        let search_url = format!(
            "{}/watch/{}",
            self.inner.anikoto_api, id
        );
        

        let response = self
            .inner
            .http
            .get(&search_url)
            .send()
            .await?
            .text()
            .await?;
        let episode_parse = Regex::new(r#"data-id="([0-9]+)""#)?;
        let mut ep_vec:Vec<AniKotoEpisode> = vec![];
        if let Some(caps) = episode_parse.captures(&response){
            let data_id = &caps[1];
            if let Ok(mut list_url) = Url::parse(&format!("{}/ajax/episode/list/{data_id}", self.inner.anikoto_api)){
                list_url.query_pairs_mut().append_pair("style", "grid").append_pair("vrf", "");
                let response = self
                .inner
                .http
                .get(list_url)
                .header(reqwest::header::REFERER, search_url)
                .header("X-Requested-With", "XMLHttpRequest")
                .header(header::ACCEPT, "application/json, text/javascript, */*; q=0.01")
                .send()
                .await?
                .text()
                .await?;
                let episode_json:Value = serde_json::from_str(&response)?;
                std::fs::write("./response.json", &episode_json.to_string());
                ep_vec = self.parse_episodes(&episode_json).await?;
            }
        }
        Ok(Some(ep_vec))
    }

    pub async fn parse_episodes(
        &self,
        episode_json: &Value
    )-> Result<Vec<AniKotoEpisode>, Box<dyn Error>>{
        let mut episode_vec: Vec<AniKotoEpisode> = vec![];
        let result = &episode_json["result"].to_string().replace("\\n", "\n").replace("\\", "");
        let episode_regex = Regex::new(r#"<a .*data-id="([a-zA-Z0-9]+)" data-num="([0-9]+)".*data-sub="([0-9])+" data-dub="([0-9])+" data-ids="([a-zA-Z0-9]+)".*>"#)?;
        for line in result.lines(){
            //dbg!(&line);
            for cap in episode_regex.captures_iter(line){
                let data_id = &cap[1].to_string();
                let data_num = &cap[2].to_string();
                let data_sub = &cap[3].to_string();
                let data_dub= &cap[4].to_string();
                let token = &cap[5];
                let episode = AniKotoEpisode{
                    data_id: data_id.to_string(),
                    data_num: data_num.to_string(),
                    sub: data_sub.to_string(),
                    dub: data_dub.to_string(),
                    token: token.to_string()
                };
                episode_vec.push(episode);
            }

        }
        
        Ok(episode_vec)
    }

    pub async fn get_streams(
        &self,
        mode: &str,
        show_title: &str,
        episode: &str,
        token: &str
    ) -> Result<AniKotoLinks, Box<dyn Error>>{
        let episode_url = format!(
            "{}/{}/ep-{}",
            self.inner.anikoto_api, show_title, episode
        );
        
        let mut server_url = Url::parse(&format!("{}/ajax/server/list", self.inner.anikoto_api))?;
        server_url.query_pairs_mut().append_pair("servers", token);

        let response = self
        .inner
        .http
        .get(server_url)
        .header("X-Requested-With", "XMLHttpRequest")
        .header(header::ACCEPT, "application/json, text/javascript, */*; q=0.01")
        .send()
        .await?
        .text()
        .await?;
        let json:Value = serde_json::from_str(&response)?;
        let servers = self.parse_streams(&json, mode)?;
        let mut caption_vec: Vec<Subtitles> = vec![];
        let mut server_vec: Vec<AniKotoServerLink> = vec![];

        for server in servers{
            if server.label.contains("HD") || server.label.contains("Vidstream"){

                let url = self.resolve_server(&server, &episode_url).await?;
                let sources = self.extract_source(&url, &server.label, &episode_url, mode).await?;
                if let Some(tracks) = sources["tracks"].as_array(){
                    for track in tracks{
                        let default = track["default"].as_bool().unwrap_or_default();
                        let link = track["file"].as_str().unwrap_or_default().to_string();
                        let label = track["label"].as_str().unwrap_or_default().to_string();
                        let subtitle_data = Subtitles{
                            default,                        
                            label: label.clone(),
                            lang: label.clone(),
                            src: link,
                        };
                        caption_vec.push(subtitle_data)

                    }
                }
                if let Some(source_url) = sources["sources"]["file"].as_str(){
                    let url = Url::parse(&url)?;
                    let origin = &url.origin().ascii_serialization();
                    let (streams, audio) = self.parse_source_url(origin, source_url).await?;
                    server_vec.push(
                    AniKotoServerLink { 
                        name: server.label, 
                        resolutions: streams,
                        audio: audio
                    }
                );    
                }
            }
            
        }
        dbg!(&server_vec);
        dbg!(&caption_vec);
        let anikoto_links = AniKotoLinks{
            streams: if !server_vec.is_empty() {Some(server_vec)} else {None},
            subs: if !caption_vec.is_empty() {Some(caption_vec)} else {None}
        };


        Ok(anikoto_links)
    }

    fn parse_streams(
        &self,
        streams: &Value,
        mode: &str
    )-> Result<Vec<AniKotoEpisodeLink>, Box<dyn Error>>{
        let result = streams["result"].to_string().replace("\\n", "\n").replace("\\", "");
        let document = Html::parse_fragment(&result);
        let groups = Selector::parse("div.type")?;
        let labels = Selector::parse("label")?;
        let items = Selector::parse("li[data-link-id")?;
        let mut servers = vec![];
        for group in document.select(&groups){
            let type_name = group.value().attr("data-type").unwrap_or_default();
            if mode.to_lowercase() == type_name.to_lowercase(){
                for item in group.select(&items){
                    let Some(token) = item.value().attr("data-link-id") else {
                        continue;
                    };
                    let name = item.text().collect::<String>();
                    servers.push(AniKotoEpisodeLink{
                        label: name,
                        token: token.into()
                    });
                }
            }
        }
        Ok(servers)
    }

    async fn resolve_server(
        &self,
        server: &AniKotoEpisodeLink,
        episode_url: &str
    )->Result<String, Box<dyn Error>>{
        
        let mut url = Url::parse(&format!("{}/ajax/server", self.inner.anikoto_api))?;
        url.query_pairs_mut().append_pair("get", &server.token);
        let response: Value = self
        .inner
        .http
        .get(url)
        .header(header::REFERER, episode_url)
        .header("X-Requested-With", "XMLHttpRequest")
        .header(header::ACCEPT, "application/json, text/javascript, */*; q=0.01")
        .send()
        .await?
        .json()
        .await?;

        let url = response["result"]["url"].to_string().replace("\"", "");
        
        Ok(url)
    }

    async fn extract_source(
        &self,
        embed: &str,
        provider: &str,
        episode_url: &str,
        mode: &str
    )-> Result<Value, Box<dyn Error>>{
        //dbg!(&embed);
        let url = Url::parse(embed)?;
        let origin = url.origin().ascii_serialization();
        let html = self
        .inner
        .http
        .get(embed)
        .header(header::REFERER, episode_url)
        .send()
        .await?
        .text()
        .await?;
        
        let data_re = Regex::new(r#"(?i)\bdata-id=["'](\d+)["']"#)?;
        let id = data_re.captures(&html)
            .map(|captures| captures[1].to_owned()).unwrap_or_default();

        let mut source_url = Url::parse(&format!("{origin}/stream/getSourcesNew"))?;
        source_url.query_pairs_mut()
        .append_pair("id", &id)
        .append_pair("mode", mode);
        
        
        let response= self
        .inner
        .http
        .get(source_url)
        .header(header::REFERER, embed)
        .header(header::ORIGIN, &origin)
        .header("X-Requested-With", "XMLHttpRequest")
        .header(header::ACCEPT, "application/json, text/javascript, */*; q=0.01")
        .send()
        .await?
        .text()
        .await?;

        

        let mut response_json: Value = serde_json::from_str(&response)?;
        let encoding = &response_json["enc"];
        if let Some(enc) = encoding.as_str(){
            
            let script_url = Html::parse_fragment(&html)
                .select(&Selector::parse("script[src]")?)
                .find_map(|element| {
                    let src = element.value().attr("src")?;
                    if src.contains("e1-player"){
                        Some(src.to_string())
                    } else{
                        None
                    }
                }).ok_or_else(|| "missing script")?;
            
                
            let script= if script_url.starts_with("//")
                {
                    format!("https:{script_url}")
                } else if script_url.starts_with('/'){
                    format!("{}{}", origin, script_url)
                } else {
                    script_url
                };
                
                let decoder = self.get_decoder(embed, &script).await?;

                let mut decrypted = self.decrypt(enc, &decoder.key, &decoder.iv)?;

                fn recursively_sign(v: &mut Value, secret: &str, ttl: u64) {
                    match v {
                        Value::String(s) => {
                            if let Ok(signed) = signed_url(s, secret, ttl) {
                                *s = signed;
                            }
                        }
                        Value::Array(arr) => {
                            for item in arr.iter_mut() {
                                recursively_sign(item, secret, ttl);
                            }
                        }
                        Value::Object(obj) => {
                            for (k, val) in obj.iter_mut() {
                                if k == "file" || k == "url" || k == "src" {
                                    if let Value::String(s) = val
                                        && let Ok(signed) = signed_url(s, secret, ttl)
                                    {
                                        *s = signed;
                                    }
                                } else {
                                    recursively_sign(val, secret, ttl);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                recursively_sign(&mut decrypted, &decoder.secret, decoder.ttl);
                response_json.as_object_mut().unwrap().insert("sources".to_string(), decrypted);
            }
        
        Ok(response_json)
    }

    async fn get_decoder(
        &self,
        embed: &str,
        script_url: &str
    ) -> Result<AnikotoDecoder, Box<dyn Error>>{
        let response= self
        .inner
        .http
        .get(script_url)
        .header(header::REFERER, embed)
        .send()
        .await?
        .text()
        .await?;
    
        let mut decoder = AnikotoDecoder::default();

        let params_re = Regex::new(r#"\bconst\s+[\w$]+="((?:\\.|[^"\\])*)",[\w$]+="((?:\\.|[^"\\])*)",[\w$]+="((?:\\.|[^"\\])*)",[\w$]+=(\d+);function\s+[\w$]+\("#).unwrap();
        for captures in params_re.captures_iter(&response) {
            let m = captures.get(0).unwrap();
            let end = m.end();
            let limit = (end + 2500).min(response.len());
            if response[end..limit].contains("AES-CBC") {
                let parse = |s: &str| -> String {
                    serde_json::from_str(&format!("\"{}\"", s)).unwrap_or_else(|_| s.to_string())
                };
                decoder.key = parse(&captures[1]);
                decoder.iv = parse(&captures[2]);
                decoder.secret = parse(&captures[3]);
                decoder.ttl = captures[4].parse::<u64>().unwrap_or(0);
                return Ok(decoder);
            }
        }

        Ok(decoder)
    }

    fn decrypt(
        &self,
        encoding: &str,
        key: &str,
        iv: &str
    ) -> Result<Value, Box<dyn Error>>{
            let mut key_bytes = [0u8; 32];
    let key_src = key.as_bytes();
    let key_len = key_src.len().min(32);
    key_bytes[..key_len].copy_from_slice(&key_src[..key_len]);

    let mut iv_bytes = [0u8; 16];
    let iv_src = iv.as_bytes();
    let iv_len = iv_src.len().min(16);
    iv_bytes[..iv_len].copy_from_slice(&iv_src[..iv_len]);

    let mut enc = encoding.to_string();
    if !enc.len().is_multiple_of(4) {
        enc.push_str(&"=".repeat(4 - (enc.len() % 4)));
    }
    let mut encrypted = base64::engine::general_purpose::URL_SAFE
        .decode(enc)?;
    let pt = cbc::Decryptor::<aes::Aes256>::new(&key_bytes.into(), &iv_bytes.into())
        .decrypt_padded::<aes::cipher::block_padding::Pkcs7>(&mut encrypted)?;

    let json_str = std::str::from_utf8(pt)?;
    let value = serde_json::from_str(json_str)?;
    Ok(value)
    
    }

    async fn parse_source_url(
        &self,
        origin: &str,
        source_url: &str
    )-> Result<(Vec<AniKotoStreamLink>, Option<Vec<AudioLink>>), Box<dyn Error>>{
        let response =
        self
        .inner
        .http
        .get(source_url)
        .header(header::REFERER, &format!("{origin}/"))
        .header(header::ORIGIN, origin)
        .header(header::USER_AGENT, self.inner.user_agent.clone())
        .send()
        .await?
        .text()
        .await?;
        
        let url = Url::parse(source_url)?;
        let resolution_re = Regex::new(r#"(?i)RESOLUTION=\d+x(\d+)"#)?;
        let audio_re = Regex::new(r#"(?i)NAME="([a-zA-Z]+)",DEFAULT=([A-Z]+).*LANGUAGE="([a-zA-Z]+)".*URI="([a-zA-Z0-9.\/]+)""#)?;
        let lines: Vec<_> = response.lines().collect();
        let mut resolutions = vec![];
        let mut audio = vec![];
        for (index, line) in lines.iter().enumerate(){
            //dbg!(&line);
            if line.contains("#EXT-X-STREAM-INF"){
                let stream_res = resolution_re
                .captures(line)
                .map(|caps| format!("{}p", &caps[1]))
                .unwrap_or_else(||"No Resolution".to_string());
            if let Some(path) = lines[index + 1..]
            .iter()
            .map(|line| line.trim())
            .find(|line| !line.is_empty() && !line.starts_with('#'))
            {

                let stream_url = url.join(path)?.to_string();
                let stream_headers = AniKotoStreamHeaders{
                    referrer: format!("{origin}/"),
                    origin: origin.to_string(),
                };
                let stream = AniKotoStreamLink{
                    resolution: stream_res,
                    headers: stream_headers,
                    url: stream_url
                };
                resolutions.push(stream)

            }
            } else if line.contains("#EXT-X-MEDIA") {
                if let Some(audio_cap) = audio_re.captures(line){
                    let default = if audio_cap[2].contains("N"){false} else {true};
                    let name = &audio_cap[1];
                    let lang = &audio_cap[2];
                    let url = url.join(&audio_cap[4])?.to_string();
                    let audio_link = AudioLink{
                        default,
                        lang_name: name.to_string(),
                        lang_short: lang.to_string(),
                        uri: url
                    };
                    audio.push(audio_link);
                }
            } else {
                continue;
           
            }
        }
        
        let audio = if audio.is_empty() {None} else {Some(audio)};
        Ok((resolutions, audio))
    }
}

fn signed_url(url: &str, secret: &str, ttl: u64) -> Result<String, Box<dyn Error>> {
    let mut parsed =
        Url::parse(url)?;
    if parsed.query_pairs().any(|(k, _)| k == "token") {
        return Ok(url.to_string());
    }

    let path = parsed.path();
    let re = Regex::new(r"(?i)/([a-f0-9]{32})/([a-f0-9]{32})/").unwrap();
    let captures = re.captures(path).ok_or_else(|| "Unexpected CDN Path")?;

    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + ttl;
    let message = format!(
        "{}|{}/{}",
        expires,
        captures[1].to_ascii_lowercase(),
        captures[2].to_ascii_lowercase()
    );

    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;

    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())?;
    mac.update(message.as_bytes());
    let signature = mac.finalize().into_bytes();

    let encode =
        |value: &[u8]| -> String { base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value) };
    let token = format!("{}.{}", encode(message.as_bytes()), encode(&signature));

    parsed.query_pairs_mut().append_pair("token", &token);
    Ok(parsed.to_string())
}

