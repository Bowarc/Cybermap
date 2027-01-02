use std::{collections::HashMap, str::FromStr, sync::Arc, time::Duration};

use osm::{
    coord::{convertion, geo::GeoBox, mercator::MercatorBox},
    element::{MercatorNWR, MercatorNode, MercatorWay, NWR},
};
use tokio::task::JoinHandle;

use super::{OSMProxyRejection, chunk::Chunk};
use crate::{api_server::ServerPool, vec2d::Vec2D};

const USER_AGENT: &str = "CybermapTests/0.1.0 (linux; x86_64)";

pub async fn reques_areas(
    areas_to_request: Vec<MercatorBox>,
    api_server_pool: ServerPool,
) -> MercatorNWR {
    let mut handles: Vec<JoinHandle<Result<SingleAreaRequestOutput, SingleAreaRequestError>>> =
        Vec::with_capacity(areas_to_request.len());

    for (i, area) in areas_to_request.into_iter().enumerate() {
        handles.push(tokio::spawn(request_area_single(
            area,
            i,
            api_server_pool.clone(),
        )));
    }

    // NOTE: This should probably hold mercator data directly instead of converting below
    let mut new_data = MercatorNWR::empty();

    for (i, handle) in handles.into_iter().enumerate() {
        let task_result = match handle.await {
            Ok(res) => res,
            Err(e) => {
                error!(
                    "Failed to receive the result of the area request task N°{} due to: {e}",
                    i + 1
                );
                continue;
            }
        };

        let (api_used, data) = match task_result {
            Ok(SingleAreaRequestOutput { api_used, data }) => (api_used, data),
            Err(e) => {
                error!("Requesting area N°{} failed due to: {e:?}", i + 1);
                continue;
            }
        };
        for (key, node) in data.nodes.into_iter() {
            if new_data.nodes.contains_key(&key) {
                warn!("New NWR already contains the node:\nKey: {key}\nData: {node:?}");
                continue;
            }
            new_data.nodes.insert(key, node);
        }

        for (key, way) in data.ways.into_iter() {
            // TODO, BUG.
            // Another call could have received an incomplete version of this OSMWay, this might be a ID duplicate
            // but it does not mean that the nodes or tags are the same
            // Find a way to merge them here
            if new_data.ways.contains_key(&key) {
                let new_ids = way
                    .nodes
                    .iter()
                    .map(|node| node.osm_id)
                    .collect::<Vec<u64>>();
                let old_ids = new_data
                    .ways
                    .get(&key)
                    .unwrap()
                    .nodes
                    .iter()
                    .map(|node| node.osm_id)
                    .collect::<Vec<u64>>();
                warn!(
                    "New NWR already contains the way:\nKey: {key}\nOld ids: {old_ids:?}\nNew ids: {new_ids:?}"
                );
                continue;
            }
            new_data.ways.insert(key, way);
        }

        // TODO: relations ?
    }

    new_data
}

// Please change the name I hate it
struct SingleAreaRequestOutput {
    api_used: Arc<str>,
    data: MercatorNWR,
}

#[derive(Debug, Clone)]
enum SingleAreaRequestError {
    NoApiAvailable,
    RequestFailed(String),
}

// NOTE: Not a big fan of this function, rethink that
// Idk why, but it feels weird, output is weird
async fn request_area_single(
    area: MercatorBox,
    area_index: usize,
    api_server_pool: ServerPool,
    // TODO: Make real error types
) -> Result<SingleAreaRequestOutput, SingleAreaRequestError> {
    const MAX_WAIT_TIME: Duration = Duration::from_secs(3);

    let api_url = {
        let start_time = std::time::Instant::now();
        loop {
            match api_server_pool.find_one_ready().await {
                Some(url) => break url,
                None => {
                    if start_time.elapsed() > MAX_WAIT_TIME {
                        warn!(
                            "Failed to find a ready api url, skipping request for area N°{area_index}"
                        );
                        return Err(SingleAreaRequestError::NoApiAvailable);
                    }
                }
            }
        }
    };
    // NOTE: Would be nice to request a bit more than necessary in order to not miss any data (geo -> mercator error)
    // like 5% ?
    debug!("Requesting data for chunk n°{}. ({area:?})", area_index + 1);
    let gbox = area.to_geo();
    // Request data for the chunk
    let data = request_area_with_url(gbox, api_url.clone())
        .await
        .map_err(|e| {
            error!("Failed to request geobox {area_index}: {gbox:?} due to: {e}");
            SingleAreaRequestError::RequestFailed(e)
        })?;

    debug!("Done, converting OSM data to mercator..");
    let mercator_data = MercatorNWR {
        nodes: data
            .nodes
            .into_iter()
            .map(|(id, node)| {
                (
                    id,
                    MercatorNode {
                        osm_id: id,
                        pos: convertion::geo_to_mercator(&node.pos),
                        tags: node.tags,
                    },
                )
            })
            .collect(),

        ways: data
            .ways
            .into_iter()
            .map(|(id, way)| {
                (
                    id,
                    MercatorWay {
                        osm_id: id,
                        nodes: way
                            .nodes
                            .iter()
                            .map(|osm_node| MercatorNode {
                                osm_id: osm_node.osm_id,
                                pos: convertion::geo_to_mercator(&osm_node.pos),
                                // FIXME: I don't like this clone, but nodes is an Arc, which i can't move out of
                                tags: osm_node.tags.clone(),
                            })
                            .collect(),
                        tags: way.tags,
                    },
                )
            })
            .collect(),
    };

    Ok(SingleAreaRequestOutput {
        api_used: api_url,
        data: mercator_data,
    })
}

pub async fn request_area_with_url(gbox: GeoBox, api_url: Arc<str>) -> Result<NWR, String> {
    debug!("Request area: {gbox:#?} at {api_url}");
    // TODO: Pass real client
    let client = reqwest::Client::new();

    let query = format!(
        r#"
[out:json][timeout:360][bbox:{},{},{},{}];
(
    way
    ['name']
    ['highway']
    ['highway' !~ 'path']
    ['highway' !~ 'steps']
    ['highway' !~ 'motorway']
    ['highway' !~ 'motorway_link']
    ['highway' !~ 'raceway']
    ['highway' !~ 'bridleway']
    ['highway' !~ 'proposed']
    ['highway' !~ 'construction']
    ['highway' !~ 'elevator']
    ['highway' !~ 'bus_guideway']
    ['highway' !~ 'footway']
    ['highway' !~ 'cycleway']
    ['foot' !~ 'no']
    ['access' !~ 'private']
    ['access' !~ 'no'];
);
(._;>;);
out;
(
    way["building"];
);
(._;>;);
out;"#,
        gbox.min().lat(),
        gbox.min().lon(),
        gbox.max().lat(),
        gbox.max().lon()
    );

    trace!("Sending: {query}");

    let request = client
        .get(api_url.to_string()) // My dev proxy is somehow turning them into 'bad requests'
        .query(&[("data", &query)])
        .header("User-Agent", USER_AGENT)
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| {
            error!("An error occured while building the request with user data: {e}");
            OSMProxyRejection::InvalidUserData
        })
        .unwrap();

    let response = client
        .execute(request)
        .await
        .map_err(|e| {
            error!(
                "An error occured while querying api server ({}) with data:\n{}\n{e}",
                api_url, query
            );
            OSMProxyRejection::InvalidUserData
        })
        .unwrap();

    if !response.status().is_success() {
        let status_code = response.status();

        error!(
            "Got a non-success code when querying api server ({}): {}",
            api_url,
            response.status()
        );

        if status_code.is_client_error() {
            return Err(String::from("Client error"));
        }

        return Err(String::from("Server failure"));
    }

    let res_body = response.text().await.map_err(|e| {
        error!(
            "An error occured while unpacking the reponse of the api server ({}): {e}",
            api_url
        );
        String::from("Failed to unpack server's response")
    })?;

    let json_body = serde_json::Value::from_str(res_body.as_str()).map_err(|e| {
        error!(
            "An error occured while trying to convert the reponse body to json: {e}\n{res_body:?}"
        );

        String::from("Failed to parse server's response")
    })?;

    osm::parsing::parse_osm_json(json_body).map_err(|e| ToString::to_string(&e))
}

pub fn split_new_data(
    split_chunks_boxes: Vec2D<MercatorBox>,
    to_request_table: Vec2D<bool>,
    new_nwr: MercatorNWR,
) -> std::vec::Vec<(Chunk, (usize, usize))> {
    assert_eq!(
        split_chunks_boxes.len(),
        to_request_table.len(),
        "We're supposed to have the same amount of chunks than elements in the table: {}, {}",
        split_chunks_boxes.len(),
        to_request_table.len(),
    );

    let mut new_chunks: Vec<(Chunk, (usize, usize))> = Vec::new(); // x, y
    for (x, y) in split_chunks_boxes
        .iter()
        // Keep only chunks that had their area requested, we're not gonna update existing chunks here
        .filter(|(x, y)| matches!(to_request_table.get(*x, *y), Some(&true)))
    {
        // debug!("Trying to fill chunk {x}, {y}");
        let chunk_rect = split_chunks_boxes.get(x, y).unwrap();

        let chunk_nodes = new_nwr.nodes
            .iter()
            .filter(|(_, node)| chunk_rect.contains_point(&node.pos))
            .map(|(id, node)| (*id, node.clone()))
            .collect::<HashMap<u64, MercatorNode>>();

        // Any way that contains at least one node in the chunk
        let chunk_ways = new_nwr.ways
            .iter()
            .filter(|(_, way)| {
                way.nodes
                    .iter()
                    .any(|node| chunk_rect.contains_point(&node.pos))
                // Maybe a better check would be to check the id against the chunk_nodes above
                // .any(|node| chunk_nodes.get(&node.osm_id).is_some())
            })
            .map(|(id, way)| (*id, way.clone()))
            .collect::<HashMap<u64, MercatorWay>>();

        // let chunk_truncated_ways = chunk_ways
        //     .iter()
        //     .map(|(id, way)| {
        //         // Something to consider also, is ways that go out of the area, and back in
        //         // Are they two ways now ?
        //         // And if so, how do we handle two ways with the same id, but a different nodeset
        //         //
        //         // Currently, we just filter out every node that is not in the area
        //         // This can create ways that are completely split, but this is a problem for another me
        //         // also, TODO, BUG
        //         let mut way_nodes = way.nodes.to_vec(); // This is a clone btw >:(
        //         way_nodes.retain(|node| chunk_rect.contains_point(&node.pos));

        //         (
        //             *id,
        //             way_nodes
        //                 .iter()
        //                 .map(|node| node.osm_id)
        //                 .collect::<Vec<u64>>(),
        //         )
        //     })
        //     .filter(|(_, way_nodesid)| !way_nodesid.is_empty())
        //     .collect::<HashMap<u64, Vec<u64>>>();

        let chunk = Chunk {
            zone: *chunk_rect,
            nodes: chunk_nodes,
            ways: chunk_ways,
            // non_truncated_ways: chunk_truncated_ways,
        };
        // debug!("Chunk: {chunk:?}");
        new_chunks.push((chunk, (x, y)));
    }
    new_chunks
}
