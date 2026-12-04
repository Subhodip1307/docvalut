use crate::structures::{ApiData, LayerSource, Manifest, ManifestPayload};
use moor::{Ac, init_client, separate_tag_n_image};
use rayon::prelude::*;
use reqwest::StatusCode;
use reqwest::header::CONTENT_TYPE;
use std::fs::{self, File};
use std::thread;
use std::time::Duration;
use std::{
    cmp::min,
    path::{Path, PathBuf},
    sync::Arc,
};
use tar::Archive;
use uuid::Uuid;

const EXPORT_PATH: &str = "/tmp/Moorage/download";
const BASE_DOMAIN: &str = "http://127.0.0.1:8000/v1/";

/*
TODO:
1.Improve error handeling,
2. Handel Unauth Error in every API
*/

pub fn push(image_reference: &str) {
    std::fs::create_dir_all(EXPORT_PATH).unwrap();
    let (image_name, tag) = separate_tag_n_image(image_reference);
    let client = init_client();
    match check_repo(image_name.clone(), client.clone()) {
        Err(e) => {
            println!("{e}");
            std::process::exit(1)
        }
        Ok(v) => {
            if !v {
                println!("No repo Found: {}", image_name);
                return;
            }
        }
    };
    // ex : image_reference :- "mongo:v1"  or "mongo"
    let exported_path = match pull_image(image_reference) {
        Ok(p) => p,
        Err(e) => {
            println!("error in 17 {e}");
            return;
        }
    }; // contains full path of the exported folder
    match unzip_image(&exported_path) {
        Ok(_) => {
            if let Err(e) = read_manifest(&exported_path, image_name, tag, client) {
                println!("{e}");
            };
        }
        Err(e) => {
            eprintln!("{e}");
        }
    }
    clear_file(exported_path);
}

fn pull_image(image_reference: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let client = reqwest::blocking::Client::builder()
        .unix_socket("/var/run/docker.sock")
        .timeout(None) // big images take a while; default is 30s
        .build()?;

    let image_export_path = Path::new(EXPORT_PATH).join(format!("{}.tar", Uuid::new_v4()));

    let mut resp = client
        .get(format!("http://localhost/images/{}/get", image_reference))
        .send()?
        .error_for_status()?;

    let mut file = File::create(&image_export_path)?;

    match resp.copy_to(&mut file) {
        Err(e) => {
            clear_file(image_export_path);
            return Err(Box::new(e));
        }
        Ok(_) => {}
    }; // streams to disk, doesn't load it all into memory
    Ok(image_export_path.with_extension(""))
}

fn clear_file(file_path: PathBuf) {
    let _ = fs::remove_dir_all(&file_path);
    let _ = fs::remove_file(file_path.with_extension("tar"));
}

fn unzip_image(package_path: &Path) -> std::io::Result<()> {
    println!(
        "the path to extrac is {:?}",
        package_path.with_extension("tar")
    );
    let mut archive = Archive::new(File::open(package_path.with_extension("tar"))?);
    archive.unpack(package_path)?;
    Ok(())
}

fn read_manifest(
    image_path: &Path,
    image_name: Arc<String>,
    tag: Arc<String>,
    client: Ac,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = File::open(image_path.join("manifest.json"))?;
    let manifests: Vec<Manifest> = serde_json::from_reader(file)?;
    let m: &Manifest = &manifests[0];
    let config_layer = create_config_layer(image_path, &m.config)?;

    let all_layers: Vec<LayerSource> = m
        .layers
        .iter()
        .map(|path| {
            let digest = format!("sha256:{}", path.rsplit('/').next().unwrap_or(""));
            m.layer_sources
                .get(&digest)
                .cloned()
                .ok_or_else(|| format!("layer {digest} not found in LayerSources"))
        })
        .collect::<Result<_, _>>()?;

    let folder_path = Arc::new(image_path.to_path_buf());

    let thread_count = {
        let cores = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        min(cores, all_layers.len() + 1)
    };
    let mut all_layers_iter = all_layers.clone();
    all_layers_iter.push(config_layer.clone());

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(thread_count) // your computed value
        .build()?;

    let errors: Vec<String> = pool.install(|| {
        all_layers_iter
            .par_iter()
            .map(|layer| {
                let data = ApiData {
                    image_name: image_name.clone(),
                    digest: layer.digest.clone(),
                    file_path: folder_path.clone(),
                };
                push_api_collections(client.clone(), data)
                    .map_err(|e| format!("{}: {}", layer.digest, e)) // Box<dyn Error> -> String
            })
            .filter_map(|result| result.err()) // keep only the errors
            .collect()
    });
    if !errors.is_empty() {
        for e in &errors {
            eprintln!("{e}");
        }
        return Err(format!(
            "{} layer(s) failed to upload, run push again to retry",
            errors.len()
        )
        .into());
    }
    println!("now uploading manifest");
    upload_manifest(client, image_name, tag, config_layer, all_layers)?;
    Ok(())
}

fn create_config_layer(
    image_path: &Path,
    config: &str,
) -> Result<LayerSource, Box<dyn std::error::Error>> {
    let config_path = image_path.join(config);
    let digest = config_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let size = std::fs::metadata(&config_path).unwrap().len();
    Ok(LayerSource {
        digest: format!("sha256:{}", digest),
        size,
        media_type: "application/vnd.oci.image.config.v1+json".into(),
    })
}

fn push_api_collections(api_client: Ac, data: ApiData) -> Result<(), Box<dyn std::error::Error>> {
    // this function will push all blobs
    if !check_blob(api_client.clone(), &data)? {
        // result is false just need to send the manifest
        return Ok(());
    };
    let session_id = create_upload_session(api_client.clone(), &data)?;
    upload_chunk(api_client.clone(), &data, &session_id)?;
    finalize_upload(api_client.clone(), &data, &session_id)?;
    Ok(())
}

// API fetch
fn check_repo(image_name: Arc<String>, client: Ac) -> Result<bool, Box<dyn std::error::Error>> {
    // check if repo is created or not
    // return false means repo is not created in server no repo found
    let resp = client
        .get(format!("{BASE_DOMAIN}push/{image_name}/check/"))
        .send()?;
    let status = resp.status();
    if status == StatusCode::OK {
        Ok(true)
    }else if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        Err("Unauthorized Request".into())  
    } 
    else if status == StatusCode::GATEWAY_TIMEOUT
        || status == StatusCode::BAD_GATEWAY
        || status == StatusCode::SERVICE_UNAVAILABLE
    {
        Err("Unreachble server".into())
    } else {
        Ok(false)
    }
}

fn check_blob(api_client: Ac, data: &ApiData) -> Result<bool, Box<dyn std::error::Error>> {
    // allowed statuscodes 200 , 404
    // return Ok(true) if we need to send the blob means 404 and Ok(false) if no need to send the blob 200 status code
    let res = api_client
        .head(format!(
            "{BASE_DOMAIN}push/{IMAGE_NAME}/blobs/{digest}",
            IMAGE_NAME = data.image_name,
            digest = data.digest
        ))
        .send()?;
    if res.status() == StatusCode::NOT_FOUND {
        return Ok(true);
    } else if res.status() == StatusCode::OK {
        return Ok(false);
    }
    Err(format!(
        "Something went wrong in Check Blob statuscode: {}",
        res.status()
    )
    .into())
}

fn create_upload_session(
    api_client: Ac,
    data: &ApiData,
) -> Result<String, Box<dyn std::error::Error>> {
    let res = api_client
        .post(format!(
            "{BASE_DOMAIN}push/{IMAGE_NAME}/blobs/uploads/",
            IMAGE_NAME = data.image_name
        ))
        .send()?;
    if res.status() != StatusCode::ACCEPTED {
        return Err(format!(
            "Something went wrong in session create, StatusCode: {}",
            res.status()
        )
        .into());
    }
    let sessions_headers_id = res.headers().get("Docker-Upload-UUID");
    let sessions_id = match sessions_headers_id {
        Some(v) => v,
        None => return Err("Docker upload ID not found".into()),
    };
    Ok(sessions_id.to_str()?.to_string())
}

fn upload_chunk(
    api_client: Ac,
    data: &ApiData,
    sessions_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = File::open(data.get_path())?;

    let res = api_client
        .patch(format!(
            "{BASE_DOMAIN}push/{IMAGE_NAME}/blobs/uploads/{upload_uuid}",
            IMAGE_NAME = data.image_name,
            upload_uuid = sessions_id
        ))
        .header(CONTENT_TYPE, "application/octet-stream")
        .body(file)
        .timeout(Duration::from_mins(60))
        .send()?;
    if res.status() == StatusCode::ACCEPTED {
        Ok(())
    } else if res.status() == StatusCode::NOT_FOUND {
        Err("Upload session not found".into())
    } else {
        Err(format!(
            "Something went wrong in Upload Chunk statuscode: {}",
            res.status()
        )
        .into())
    }
}

fn finalize_upload(
    api_client: Ac,
    data: &ApiData,
    sessions_id: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let res = api_client
        .put(format!(
            "{BASE_DOMAIN}push/{IMAGE_NAME}/blobs/uploads/{upload_uuid}?digest={digest}",
            IMAGE_NAME = data.image_name,
            upload_uuid = sessions_id,
            digest = data.digest
        ))
        .timeout(Duration::from_mins(5))
        .send()?;

    if res.status() == StatusCode::CREATED {
        return Ok(());
    } else if res.status() == StatusCode::NOT_FOUND
        || res.status() == StatusCode::BAD_REQUEST
        || res.status() == StatusCode::INTERNAL_SERVER_ERROR
    {
        let status_code = res.status();
        let data: serde_json::Value = res.json().unwrap_or(serde_json::json!({}));
        return Err(format!(
            "{}",
            data["error"].as_str().unwrap_or(&format!(
                "Something Went wrong in inalize upload (status {})",
                status_code
            ))
        )
        .into());
    }
    Err(format!(
        "Something went wrong in finalize upload, StatusCode {}",
        res.status()
    )
    .into())
}

fn upload_manifest(
    api_client: Ac,
    image_name: Arc<String>,
    tag: Arc<String>,
    config_layer: LayerSource,
    all_layers: Vec<LayerSource>,
) -> Result<(), Box<dyn std::error::Error>> {
    let url = format!("{BASE_DOMAIN}push/{}/manifests/{}", image_name, tag);
    let menifest = ManifestPayload::new(config_layer, all_layers);

    let res = api_client.put(url).json(&menifest).send()?;

    if res.status() == StatusCode::CREATED {
        return Ok(());
    } else if res.status() == StatusCode::NOT_FOUND || res.status() == StatusCode::BAD_REQUEST {
        let data: serde_json::Value = res.json()?;
        return Err(format!(
            "{}",
            data["error"].as_str().unwrap_or("Something Went wrong")
        )
        .into());
    }
    Err(format!(
        "Something went wrong in Manifest upload, StatusCode {}",
        res.status()
    )
    .into())
}
