use aria2_core::selector::param_expander;
use base64::prelude::*;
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

use crate::{DEFAULT_AGENT, Subtitles, Cached};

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
    pub resolutions: Vec<AniKotoStreamLink>
}

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct AniKotoStreamLink {
    pub resolution: String,
    pub headers: AniKotoStreamHeaders,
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
        dbg!(&search_url);
        let response = self
            .inner
            .http
            .get(search_url)
            .send()
            .await?
            .text()
            .await?
            .replace("\n", " ");
        
        let mut results = Vec::new();
        // let content_before_sidebar = match response.as_str().find("id=\"main-sidebar\"") {
        //     Some(index) => &response[..index],
        //     None => &response,
        // };
        let single_line = response.replace("\n", " "); //Flatten response
        let structed_lines = single_line.replace(
            "<div class=\"info\">",
            "\n<div class=\"info\">",
        ); //Structure text at film detail divs
        
        // std::fs::write("./response.txt", &structed_lines);

        let data_jp_regex = Regex::new(
            r#"href="https:\/\/anikoto.cz\/watch\/([a-zA-Z0-9-]+)\/ep-1" data-jp="([a-zA-Z0-9!@#$%^&*() ]+)""#,
        )?;

        for line in structed_lines.lines() {
            if let Some(caps) = data_jp_regex.captures(line) {
                //let split_pos = caps[1].char_indices().nth_back(4).unwrap().0;
                let anime_id = &caps[1];
                let anime_title = &caps[2];

                if anime_title == title{
                    let episodes = self.get_episodes(&anime_id).await?;
                    let show_id = AniKotoId {
                        anikoto_id: Some(anime_id.to_string()),
                        title: Some(anime_title.to_string()),

                        episodes,
                    };
                    results.push(show_id);    
                }       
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
        dbg!(&servers);
        let mut server_vec: Vec<AniKotoServerLink> = vec![];
        for server in servers{
            let url = self.resolve_server(&server, &episode_url).await?;
            let sources = self.extract_source(&url, &server.label, &episode_url, mode).await?;
            //dbg!(&sources);
            if let Some(source_url) = sources["sources"]["file"].as_str(){
                let url = Url::parse(&url)?;
                let origin = &url.origin().ascii_serialization();
                let streams = self.parse_source_url(origin, source_url).await?;
                server_vec.push(
                AniKotoServerLink { name: server.label, resolutions: streams }
            );    
            }
            
        }
        let anikoto_links = AniKotoLinks{streams: Some(server_vec)};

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
        dbg!(&embed);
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
        
        dbg!(&source_url);
        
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
    )-> Result<Vec<AniKotoStreamLink>, Box<dyn Error>>{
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
        //let mut resolutions = vec![];
        dbg!(&source_url);
        
        let url = Url::parse(source_url)?;
        let resolution_re = Regex::new(r#"(?i)RESOLUTION=\d+x(\d+)"#)?;
        
        let lines: Vec<_> = response.lines().collect();
        let mut resolutions = vec![];
        for (index, line) in lines.iter().enumerate(){
            dbg!(&line);
            if !line.contains("#EXT-X-STREAM-INF"){
                continue;
            }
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
                dbg!(&stream_url);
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
        }

        Ok(resolutions)
    }

    // pub async fn get_episode_m3u8(
    //     &self,
    //     mode: &str,
    //     episode_id: u32,
    // ) -> Result<AniKotoLinks, Box<dyn Error>> {
    //     let search_url = format!(
    //         "{}/api/theme/episode/servers?episodeId={}",
    //         self.inner.anikoto_api, episode_id
    //     );

    //     let response: String = self
    //         .inner
    //         .http
    //         .get(&search_url)
    //         .send()
    //         .await?
    //         .text()
    //         .await?;

    //     let formatted_response = response
    //         .replace("\\", "")
    //         .replace("server-item", "\nserver-item");
        

    //     let zoko_pattern = format!(
    //         ".*data-type=\"{mode}\".*data-server-name=\"ZokoAnime\".*data-hash=\"([^\"]*)\".*"
    //     );
    //     let zoko_re = Regex::new(&zoko_pattern)?;
    //     let mut links = AniKotoLinks::default();
    //     if let Some(caps) = zoko_re.captures(&formatted_response) {
    //         let hash = &caps[1];

    //         let decoded_bytes = BASE64_STANDARD.decode(hash)?;
    //         let decoded_hash = String::from_utf8(decoded_bytes)?;
    //         dbg!(&decoded_hash);

    //         let refr_re = Regex::new(r#"^(https?://[^/]*).*"#)?;
    //         let refr = match refr_re.captures(&decoded_hash) {
    //             Some(c) => &c[1].to_string(),
    //             None => "",
    //         };

    //         let mal_re = Regex::new(r#".*/mal/([0-9]+)/.*"#)?;
    //         let mal = match mal_re.captures(&decoded_hash) {
    //             Some(c) => &c[1].to_string(),
    //             None => "",
    //         };

    //         let blob = self.get_blob(&decoded_hash).await?;
    //         let blob_json: Value = serde_json::from_str(&blob)?;
    //         //dbg!(&blob_json);
    //         if let Ok(file) = std::fs::File::create("blob.json") {
    //             serde_json::to_writer(file, &blob_json);
    //         };
    //         let m3u8_master = match blob_json["src"].as_str() {
    //             Some(x) => x,
    //             None => "",
    //         };
    //         let subtitles = match blob_json["subtitles"].as_array() {
    //             Some(a) => a,
    //             None => &vec![],
    //         };
    //         let mut sub_list = vec![];
    //         for sub in subtitles {
    //             let y = serde_json::from_value::<Subtitles>(sub.clone())?;
    //             sub_list.push(y);
    //         }
    //         let playlist = self.get_playlist(m3u8_master, &refr).await?;
            
    //         &dbg!(&refr);
    //         links = self.get_video_link(&m3u8_master, &refr, sub_list).await?;
    //     }

    //     Ok(links)
    // }

    // async fn get_blob(&self, hash: &str) -> Result<String, Box<dyn Error>> {
    //     let mut blob_bytes = vec![];
    //     let mut blob = String::new();

    //     let mut key = vec![
    //         111, 116, 97, 107, 117, 45, 101, 109, 98, 101, 100, 45, 118, 49,
    //     ];

    //     let response: String = self.inner.http.get(hash).send().await?.text().await?;
    //     let blob_re = Regex::new(r#".*window.__P="([^"]*)".*"#)?;
    //     if let Some(blob_caps) = blob_re.captures(&response) {
    //         let encoded = &blob_caps[1];
    //         let decoded_bytes = BASE64_STANDARD.decode(encoded)?;
    //         for byte in decoded_bytes {
    //             let char = byte ^ key[0];
    //             blob_bytes.push(char);

    //             let first = key.remove(0);
    //             key.push(first);
    //         }
    //         blob = String::from_utf8(blob_bytes)?;
    //     }

    //     Ok(blob)
    // }

    // async fn get_playlist(
    //     &self,
    //     m3u8_master: &str,
    //     referrer: &str
    // ) -> Result<String, Box<dyn Error>> {
    //     let response = self
    //         .inner
    //         .http
    //         .get(m3u8_master)
    //         .header(reqwest::header::REFERER, referrer)
    //         .send()
    //         .await?
    //         .text()
    //         .await?;
    //     dbg!(&response);
    
    //     Ok(String::new())
    // }

    // async fn get_video_link(
    //     &self,
    //     link: &str,
    //     referrer: &str,
    //     subtitles: Vec<Subtitles>,
    // ) -> Result<AniKotoLinks, Box<dyn Error>> {
    //     //dbg!(link);
    //     let link_response = self
    //         .inner
    //         .http
    //         .get(link)
    //         .header(reqwest::header::REFERER, referrer)
    //         .send()
    //         .await?
    //         .text()
    //         .await?;
    //     //dbg!(&link_response);
    //     let mut link_map: Vec<AniKotoEpisodeLink> = vec![];
    //     let mut audio: Vec<AniKotoAudioLink> = vec![];
    //     let lines: Vec<&str> = link_response.lines().map(|s| s.trim()).collect();
        
    //     for line in lines {
    //         dbg!(&line);
    //         if line.contains("TYPE=AUDIO"){
    //             let split: Vec<&str> = line.split(",").collect();
    //             let group_id = split[1].replace("GROUP-ID=", "").replace("\"", "");
    //             let lang_name= split[2].replace("NAME=", "").replace("\"", "");
    //             let lang_short = split[3].replace("LANGUAGE=", "").replace("\"", "");
    //             let def = split[4].replace("DEFAULT=", "").replace("\"", "");
    //             let auto_select = split[5].replace("AUTOSELECT=", "").replace("\"", "");
    //             let uri = split[6].replace("URI=", "").replace("\"", "");
    //             let link_stub = link.replace("master.m3u8", "");
    //             let audio_link = AniKotoAudioLink{
    //                 group_id,
    //                 lang_name,
    //                 lang_short,
    //                 uri: format!("{link_stub}{uri}"),
    //                 def: if def == "YES" {true} else {false},
    //                 auto_select: if auto_select == "YES" {true} else {false}
    //             };
    //             audio.push(audio_link);
    //         }
    //         if !line.starts_with("#") {
    //             let split: Vec<&str> = line.split("/").collect();
    //             let resolution = format!("{}p", split[0]);
    //             let link_stub = link.replace("master.m3u8", "");
    //             let link = format!("{link_stub}{line}");
    //             let episodes = AniKotoEpisodeLink {
    //                 quality: resolution,
    //                 referrer: referrer.to_string(),
    //                 embed_url: link,
    //                 sub: subtitles.clone(),
    //             };
    //             link_map.push(episodes);
    //         }
            
    //     }
    //     let links = AniKotoLinks{
    //         episodes: Some(link_map),
    //         audio: Some(audio)
    //     };
    //     Ok(links)
    // }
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

