use std::{collections::HashMap, str::FromStr, sync::Arc, time::Duration};

use osm::{
    coord::{convertion, geo::GeoBox, mercator::MercatorBox},
    element::{MercatorNode, MercatorWay, NWR},
};

use super::{OSMProxyRejection, chunk::Chunk};
use crate::{api_server::ServerPool, vec2d::Vec2D};

const USER_AGENT: &str = "CybermapTests/0.1.0 (linux; x86_64)";

pub async fn reques_areas(
    areas_to_request: &[MercatorBox],
    api_server_pool: ServerPool,
) -> (
    std::collections::HashMap<u64, osm::element::MercatorNode>,
    std::collections::HashMap<u64, osm::element::MercatorWay>,
) {
    // NOTE: This should probably hold mercator data directly instead of converting below
    let mut new_data: NWR = NWR::default();
    for (i, chunk_rect) in areas_to_request.iter().enumerate() {
        // NOTE: Would be nice to request a bit more than necessary in order to not miss any data (geo -> mercator error)
        // like 5% ?
        debug!("Requesting data for chunk n°{}. ({chunk_rect:?})", i + 1);
        let gbox = chunk_rect.to_geo();
        let api_url = match api_server_pool.find_one_ready().await {
            Some(url) => url,
            None => {
                warn!(
                    "Failed to find a ready api url, skipping new chunk fetch after: {i} requests"
                );
                break;
            }
        };

        // Request data for the chunk
        let data = match request_area_with_url(gbox, api_url).await {
            Ok(data) => data,
            Err(e) => {
                error!("Failed to request geobox {i}: {gbox:?} due to: {e}");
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

    // STATE: We have a lot of geo data, but we work in mercator coordinates
    debug!("Done, converting OSM data to mercator..");
    let new_nodes = new_data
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
        .collect::<HashMap<u64, MercatorNode>>();
    let new_ways = new_data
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
        .collect::<HashMap<u64, MercatorWay>>();

    (new_nodes, new_ways)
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
    new_nodes: std::collections::HashMap<u64, osm::element::MercatorNode>,
    new_ways: std::collections::HashMap<u64, osm::element::MercatorWay>,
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
        debug!("Trying to fill chunk {x}, {y}");
        let chunk_rect = split_chunks_boxes.get(x, y).unwrap();

        let chunk_nodes = new_nodes
            .iter()
            .filter(|(_, node)| chunk_rect.contains_point(&node.pos))
            .map(|(id, node)| (*id, node.clone()))
            .collect::<HashMap<u64, MercatorNode>>();

        // Any way that contains at least one node in the chunk
        let chunk_ways = new_ways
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
