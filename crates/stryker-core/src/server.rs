use crate::engine::StrykerEngine;
use crate::project::read_project;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use stryker_api::StrykerConfig;
use stryker_instrumenter::{FileInput, Instrumenter, InstrumenterOptions};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// JSON-RPC 2.0 server implementing Stryker's Mutation Server Protocol v0.4.0
/// (`configure`, `discover`, `mutationTest`) over `stdio` or TCP `socket`.
pub struct StrykerServer {
    cwd: PathBuf,
    config: StrykerConfig,
}

impl StrykerServer {
    pub fn new(cwd: PathBuf, config: StrykerConfig) -> Self {
        Self { cwd, config }
    }

    pub async fn serve_stdio(mut self) -> Result<()> {
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        self.handle_stream(stdin, stdout).await
    }

    pub async fn serve_socket(mut self, address: &str, port: u16) -> Result<()> {
        let listener = TcpListener::bind((address, port)).await?;
        let local_addr = listener.local_addr()?;
        println!("{}", json!({ "port": local_addr.port() }));
        let (stream, _) = listener.accept().await?;
        let (reader, writer) = stream.into_split();
        self.handle_stream(reader, writer).await
    }

    async fn handle_stream<R, W>(&mut self, reader: R, mut writer: W) -> Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await? {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let req: Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(e) => {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": null,
                        "error": { "code": -32700, "message": e.to_string() }
                    });
                    write_json_line(&mut writer, &resp).await?;
                    continue;
                }
            };
            let id = req.get("id").cloned().unwrap_or(Value::Null);
            let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let params = req.get("params").cloned().unwrap_or(json!({}));

            let response = match method {
                "configure" => {
                    if let Some(cfg_path) = params.get("configFilePath").and_then(|v| v.as_str()) {
                        if let Ok(engine) =
                            StrykerEngine::from_dir(self.cwd.clone(), Some(cfg_path.as_ref()), None)
                        {
                            self.config = engine.config().clone();
                        }
                    }
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "version": "0.4.0" }
                    })
                }
                "discover" => match self.handle_discover(&params) {
                    Ok(files) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "files": files }
                    }),
                    Err(e) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32000, "message": e.to_string() }
                    }),
                },
                "mutationTest" => {
                    let mut cfg = self.config.clone();
                    if let Some(files) = params.get("files").and_then(|v| v.as_array()) {
                        let pats: Vec<String> = files
                            .iter()
                            .filter_map(|f| f.get("path").and_then(|p| p.as_str()).map(|s| s.to_string()))
                            .collect();
                        if !pats.is_empty() {
                            cfg.mutate = pats;
                        }
                    }
                    let engine = StrykerEngine::with_config(self.cwd.clone(), cfg);
                    match engine.run().await {
                        Ok(out) => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "files": out.report.files }
                        }),
                        Err(e) => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32000, "message": e.to_string() }
                        }),
                    }
                }
                _ => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("Method not found: {method}") }
                }),
            };

            write_json_line(&mut writer, &response).await?;
        }
        Ok(())
    }

    fn handle_discover(&self, _params: &Value) -> Result<Value> {
        let project = read_project(&self.cwd, &self.config)?;
        let inputs: Vec<FileInput> = project
            .files_to_mutate
            .iter()
            .filter_map(|rel| {
                let f = project.files.get(rel)?;
                Some(FileInput {
                    name: rel.clone(),
                    content: f.original_content.clone()?,
                    mutate_ranges: f.mutate_ranges.clone(),
                })
            })
            .collect();
        let excluded: HashSet<String> = self
            .config
            .mutator
            .excluded_mutations
            .iter()
            .cloned()
            .collect();
        let inst = Instrumenter::new(InstrumenterOptions {
            excluded_mutations: excluded,
            ignorers: self.config.ignorers.clone(),
            global_namespace: None,
            no_header: true,
        });
        let res = inst.instrument(&inputs)?;
        let mut by_file: serde_json::Map<String, Value> = serde_json::Map::new();
        for m in res.mutants {
            let entry = by_file
                .entry(m.file_name.clone())
                .or_insert_with(|| json!({ "mutants": [] }));
            entry["mutants"].as_array_mut().unwrap().push(json!({
                "id": m.id,
                "mutatorName": m.mutator_name,
                "replacement": m.replacement,
                "location": m.location.to_schema_location(),
            }));
        }
        Ok(Value::Object(by_file))
    }
}

async fn write_json_line<W: AsyncWrite + Unpin>(writer: &mut W, val: &Value) -> Result<()> {
    let mut s = serde_json::to_string(val)?;
    s.push('\n');
    writer.write_all(s.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}
