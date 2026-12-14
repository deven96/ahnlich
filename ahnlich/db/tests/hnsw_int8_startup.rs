#![cfg(feature = "server")]

use ahnlich_db::cli::{Cli, Commands};
use ahnlich_db::server::handler::Server;
use ahnlich_similarity::hnsw::{HNSWConfig, index::HNSW};
use ahnlich_similarity::{EmbeddingKey, LinearAlgorithm};
use clap::Parser;

// Run in its own integration-test process because the startup policy is process-wide.
#[tokio::test]
async fn hnsw_int8_startup_policy_applies_to_new_and_restored_indexes() {
    let vector = EmbeddingKey::new(vec![1.0; 17]);
    let make_index = || {
        let index = HNSW::new_with_startup_counter_shards(
            HNSWConfig::default(),
            LinearAlgorithm::CosineSimilarity,
        );
        index.insert(std::slice::from_ref(&vector)).unwrap();
        index
    };
    let control = make_index();
    let control_size = control.size();
    let snapshot = serde_json::to_vec(&control).unwrap();

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let supports_int8 = pulp::x86::V3::try_new().is_some();
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let supports_int8 = false;

    for opt_out in [false, true] {
        let args = ["ahnlich-db", "run"]
            .into_iter()
            .chain(opt_out.then_some("--disable-hnsw-int8"));
        let Commands::Run(config) = Cli::try_parse_from(args).unwrap().command;
        assert_eq!(config.disable_hnsw_int8, opt_out);
        let _server = Server::new_with_config(&config.os_select_port())
            .await
            .unwrap();

        let cache_bytes = if supports_int8 && !opt_out {
            vector.as_slice().len()
        } else {
            0
        };
        let restored: HNSW<LinearAlgorithm> = serde_json::from_slice(&snapshot).unwrap();
        assert_eq!(make_index().size(), control_size + cache_bytes);
        assert_eq!(restored.size(), control_size + cache_bytes);
    }

    eprintln!("Checked startup policy with AVX2 scoring support: {supports_int8}");
}
