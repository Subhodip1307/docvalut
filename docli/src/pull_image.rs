use crate::structures::{DockerManifest, LayerSource, ManifestPayload};
use moor::{Ac, init_client, separate_tag_n_image};
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tar::Builder;
use urlencoding::encode;
use uuid::Uuid;
use std::time::Duration;

const EXPORT_PATH: &str = "/tmp/Moorage/download";
const BASE_DOMAIN: &str = "http://127.0.0.1:9000/v1/pull/";

pub fn pull(image_reference: &str) {
    match pull_image(image_reference) {
        Ok(_) => println!("Image Pulled & Saved"),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1)
        }
    }
    // TODO: the cleanup here
}

fn pull_image(image_reference: &str) -> Result<(), Box<dyn std::error::Error>> {
    let (image, tag) = separate_tag_n_image(image_reference);
    let client = init_client();
    let manifest = match fetch_manifest(client.clone(), image.clone(), tag.clone()) {
        Ok(v) => v,
        Err(e) => return Err(format!("error in fetch_manifest: {e}").into()),
    };
    let working_path = genarate_path()?;
    // downloading config
    let config_hash = match manifest.config.digest.split_once(":") {
        Some(v) => v,
        None => return Err("Unable to get Hash".into()),
    };
    let config_filename = format!("{}.json", config_hash.1);
    let config_path = working_path.join(&config_filename);
    if let Err(e) = download_blob(
        client.clone(),
        &manifest.config.digest,
        &config_path,
        image.clone(),
    ) {
        return Err(format!("Error in downloading config {e}").into());
    };

    let layer_paths = download_all_manifest(client, manifest.layers, &working_path, image.clone())?;
    // Create Docker save manifest.json
    let docker_manifest = vec![DockerManifest {
        config: config_filename,
        repo_tags: vec![format!("{}:{}", image, tag)], //don't put 'image_reference' as may contains spaces
        layers: layer_paths,
    }];
    let json = serde_json::to_string_pretty(&docker_manifest)?;
    std::fs::write(working_path.join("manifest.json"), json)?;
    // making a zip
    let file = File::create(working_path.with_extension("tar"))?;
    let mut archive = Builder::new(file);
    archive.append_dir_all(".", working_path)?;
    archive.finish()?;
    Ok(())
}

fn genarate_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let new_path = Path::new(&format!("{EXPORT_PATH}/{}", Uuid::new_v4())).to_owned();
    std::fs::create_dir_all(&new_path)?;
    Ok(new_path)
}

fn fetch_manifest(
    client: Ac,
    image: Arc<String>,
    tag: Arc<String>,
) -> Result<ManifestPayload, Box<dyn std::error::Error>> {
    let res = client
        .get(format!(
            "{BASE_DOMAIN}manifests/?repository={}&reference={}",
            encode(&image),
            encode(&tag)
        ))
        .send()?;
    // we can't have 400 bad request here
    if res.status() == StatusCode::UNAUTHORIZED || res.status() == StatusCode::FORBIDDEN {
        Err("Unauthorized Request".into())
    }else
    if res.status() == StatusCode::NOT_FOUND {
        Err("fetch manifest details: not found".into())
    } else if res.status() == StatusCode::OK {
        Ok(res.json::<ManifestPayload>()?)
    } else {
        Err(format!("fetch manifest error StatusCode : {}", res.status()).into())
    }
}

fn download_blob(
    client: Ac,
    digest: &str,
    desination: &Path,
    image: Arc<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut res = client
        .get(format!(
            "{BASE_DOMAIN}blobs/?repository={}&digest={}",
            encode(&image),
            encode(&digest)
        ))
        .timeout(Duration::from_secs(60 * 60))
        .send()?;
    if res.status() == StatusCode::NOT_FOUND {
        return Err(format!("Blob file not found, digest: {digest}").into());
    } else if res.status() == StatusCode::OK {
        // file
        let mut file = File::create(desination)?;
        let mut buffer = [0u8; 1024 * 1024];
        let mut hasher = Sha256::new();
        loop {
            let n = res.read(&mut buffer)?;
            if n == 0 {
                break; // EOF: stream finished
            }
            hasher.update(&buffer[..n]);
            file.write_all(&buffer[..n])?;
        }
        let actual = format!("sha256:{}", hex::encode(hasher.finalize()));
        if actual != digest {
            return Err(format!("Digest mismatch: expected {digest}, got {actual}").into());
        }
        Ok(())
    } else {
        Err(format!("Download blob error StatusCode : {}", res.status()).into())
    }
}

fn download_all_manifest(
    client: Ac,
    layers: Vec<LayerSource>,
    wdir: &Path,
    image: Arc<String>,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut layers_path = vec![String::new(); layers.len()];
    for (i, v) in layers.iter().enumerate() {
        let layer_dir = wdir.join(format!("layer-{i}"));
        std::fs::create_dir_all(&layer_dir)?;
        let layer_path = layer_dir.join("layer.tar");
        if let Err(e) = download_blob(client.clone(), &v.digest, &layer_path, image.clone()) {
            return Err(format!("Error in downloading layers number {i}:  {e}").into());
        };
        layers_path[i] = format!("layer-{i}/layer.tar");
    }
    Ok(layers_path)
}
