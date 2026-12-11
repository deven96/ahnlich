use crate::cli::ServerConfig;
use crate::engine::operations;
use crate::engine::store::StoreHandler;
use crate::engine::store::StoresSnapshot;
use crate::errors::ServerError;
use crate::server::cluster::{build_cluster_runtime, initialize_cluster_runtime};
use crate::server::cluster_forwarding::forwarded_request;
use crate::server::cluster_mutations::submit_db_command;
use crate::server::cluster_queries::{
    cluster_info_response, list_stores_response, read_store_handler,
};
use crate::server::cluster_tasks::spawn_cluster_tasks;
use crate::server::store_runtime::StoreRuntime;
use ahnlich_replication::types::DbCommand;
use ahnlich_types::db::pipeline::db_query::Query;
use ahnlich_types::services::db_service::db_service_server::{DbService, DbServiceServer};
use ahnlich_types::shared::cluster::{ClusterInfoQuery, ClusterInfoResponse};
use ahnlich_types::shared::info::ErrorResponse;

use ahnlich_types::client as types_client;
use ahnlich_types::db::{pipeline, query, server};
use std::future::Future;
use std::io::Result as IoResult;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use task_manager::BlockingTask;
use task_manager::TaskManager;

use tokio_util::sync::CancellationToken;
use utils::allocator::GLOBAL_ALLOCATOR;
use utils::auth::{AuthConfig, AuthInterceptor, load_tls_config};
use utils::connection_layer::trace_with_parent;

use utils::server::{AhnlichServerUtils, ListenerStreamOrAddress, ServerUtilsConfig};
use utils::{client::ClientHandler, persistence::Persistence};

const SERVICE_NAME: &str = "ahnlich-db";

#[derive(Debug)]
pub struct Server {
    listener: ListenerStreamOrAddress,
    runtime: StoreRuntime,
    client_handler: Arc<ClientHandler>,
    task_manager: Arc<TaskManager>,
    config: ServerConfig,
}

#[tonic::async_trait]
impl DbService for Server {
    #[tracing::instrument(skip_all)]
    async fn create_store(
        &self,
        request: tonic::Request<query::CreateStore>,
    ) -> std::result::Result<tonic::Response<server::Unit>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                let (): () = submit_db_command!(
                    cluster,
                    metadata,
                    query::CreateStore,
                    params,
                    DbCommand::CreateStore,
                    |mut client, request| async move {
                        client
                            .create_store(request)
                            .await
                            .map(|_| tonic::Response::new(()))
                    }
                )
                .await?;
            }
            StoreRuntime::Standalone(store_handler) => {
                operations::create_store(store_handler, params)?;
            }
        }

        Ok(tonic::Response::new(server::Unit {}))
    }

    #[tracing::instrument(skip_all)]
    async fn get_key(
        &self,
        request: tonic::Request<query::GetKey>,
    ) -> std::result::Result<tonic::Response<server::Get>, tonic::Status> {
        let params = request.into_inner();
        let result = read_store_handler(&self.runtime, |store_handler| {
            operations::get_key(store_handler, params)
        })?;
        Ok(tonic::Response::new(result))
    }

    #[tracing::instrument(skip_all)]
    async fn get_pred(
        &self,
        request: tonic::Request<query::GetPred>,
    ) -> std::result::Result<tonic::Response<server::Get>, tonic::Status> {
        let params = request.into_inner();
        let result = read_store_handler(&self.runtime, |store_handler| {
            operations::get_pred(store_handler, params)
        })?;
        Ok(tonic::Response::new(result))
    }

    #[tracing::instrument(skip_all)]
    async fn get_sim_n(
        &self,
        request: tonic::Request<query::GetSimN>,
    ) -> std::result::Result<tonic::Response<server::GetSimN>, tonic::Status> {
        let params = request.into_inner();
        let result = read_store_handler(&self.runtime, |store_handler| {
            operations::get_sim_n(store_handler, params)
        })?;
        Ok(tonic::Response::new(result))
    }

    #[tracing::instrument(skip_all)]
    async fn ping(
        &self,
        _request: tonic::Request<query::Ping>,
    ) -> std::result::Result<tonic::Response<server::Pong>, tonic::Status> {
        Ok(tonic::Response::new(server::Pong {}))
    }

    #[tracing::instrument(skip_all)]
    async fn create_pred_index(
        &self,
        request: tonic::Request<query::CreatePredIndex>,
    ) -> std::result::Result<tonic::Response<server::CreateIndex>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let created_indexes = (match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::CreatePredIndex,
                    params,
                    DbCommand::CreatePredIndex,
                    |mut client, request| async move {
                        client.create_pred_index(request).await.map(|response| {
                            response.map(|response| response.created_indexes as usize)
                        })
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => {
                operations::create_pred_index(store_handler, params)?
            }
        }) as u64;

        Ok(tonic::Response::new(server::CreateIndex {
            created_indexes,
        }))
    }

    #[tracing::instrument(skip_all)]
    async fn create_non_linear_algorithm_index(
        &self,
        request: tonic::Request<query::CreateNonLinearAlgorithmIndex>,
    ) -> std::result::Result<tonic::Response<server::CreateIndex>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let created_indexes = (match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::CreateNonLinearAlgorithmIndex,
                    params,
                    DbCommand::CreateNonLinearAlgorithmIndex,
                    |mut client, request| async move {
                        client
                            .create_non_linear_algorithm_index(request)
                            .await
                            .map(|response| {
                                response.map(|response| response.created_indexes as usize)
                            })
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => {
                operations::create_non_linear_algorithm_index(store_handler, params)?
            }
        }) as u64;

        Ok(tonic::Response::new(server::CreateIndex {
            created_indexes,
        }))
    }

    #[tracing::instrument(skip_all)]
    async fn drop_pred_index(
        &self,
        request: tonic::Request<query::DropPredIndex>,
    ) -> std::result::Result<tonic::Response<server::Del>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let deleted_count = (match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::DropPredIndex,
                    params,
                    DbCommand::DropPredIndex,
                    |mut client, request| async move {
                        client.drop_pred_index(request).await.map(|response| {
                            response.map(|response| response.deleted_count as usize)
                        })
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => {
                operations::drop_pred_index(store_handler, params)?
            }
        }) as u64;

        Ok(tonic::Response::new(server::Del { deleted_count }))
    }

    #[tracing::instrument(skip_all)]
    async fn drop_non_linear_algorithm_index(
        &self,
        request: tonic::Request<query::DropNonLinearAlgorithmIndex>,
    ) -> std::result::Result<tonic::Response<server::Del>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let deleted_count = (match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::DropNonLinearAlgorithmIndex,
                    params,
                    DbCommand::DropNonLinearAlgorithmIndex,
                    |mut client, request| async move {
                        client
                            .drop_non_linear_algorithm_index(request)
                            .await
                            .map(|response| {
                                response.map(|response| response.deleted_count as usize)
                            })
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => {
                operations::drop_non_linear_algorithm_index(store_handler, params)?
            }
        }) as u64;

        Ok(tonic::Response::new(server::Del { deleted_count }))
    }

    #[tracing::instrument(skip_all)]
    async fn del_key(
        &self,
        request: tonic::Request<query::DelKey>,
    ) -> std::result::Result<tonic::Response<server::Del>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let deleted_count = (match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::DelKey,
                    params,
                    DbCommand::DelKey,
                    |mut client, request| async move {
                        client.del_key(request).await.map(|response| {
                            response.map(|response| response.deleted_count as usize)
                        })
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => operations::del_key(store_handler, params)?,
        }) as u64;

        Ok(tonic::Response::new(server::Del { deleted_count }))
    }

    #[tracing::instrument(skip_all)]
    async fn del_pred(
        &self,
        request: tonic::Request<query::DelPred>,
    ) -> std::result::Result<tonic::Response<server::Del>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let deleted_count = (match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::DelPred,
                    params,
                    DbCommand::DelPred,
                    |mut client, request| async move {
                        client.del_pred(request).await.map(|response| {
                            response.map(|response| response.deleted_count as usize)
                        })
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => operations::del_pred(store_handler, params)?,
        }) as u64;

        Ok(tonic::Response::new(server::Del { deleted_count }))
    }

    #[tracing::instrument(skip_all)]
    async fn clear_store(
        &self,
        request: tonic::Request<query::ClearStore>,
    ) -> std::result::Result<tonic::Response<server::Del>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let deleted_count = (match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::ClearStore,
                    params,
                    DbCommand::ClearStore,
                    |mut client, request| async move {
                        client.clear_store(request).await.map(|response| {
                            response.map(|response| response.deleted_count as usize)
                        })
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => {
                operations::clear_store(store_handler, params)?
            }
        }) as u64;

        Ok(tonic::Response::new(server::Del { deleted_count }))
    }

    #[tracing::instrument(skip_all)]
    async fn drop_store(
        &self,
        request: tonic::Request<query::DropStore>,
    ) -> std::result::Result<tonic::Response<server::Del>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let deleted_count = (match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::DropStore,
                    params,
                    DbCommand::DropStore,
                    |mut client, request| async move {
                        client.drop_store(request).await.map(|response| {
                            response.map(|response| response.deleted_count as usize)
                        })
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => {
                operations::drop_store(store_handler, params)?
            }
        }) as u64;

        Ok(tonic::Response::new(server::Del { deleted_count }))
    }

    #[tracing::instrument(skip_all)]
    async fn drop_schema(
        &self,
        request: tonic::Request<query::DropSchema>,
    ) -> std::result::Result<tonic::Response<server::Del>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let dropped = match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::DropSchema,
                    params,
                    DbCommand::DropSchema,
                    |mut client, request| async move {
                        client
                            .drop_schema(request)
                            .await
                            .map(|response| response.map(|response| response.deleted_count))
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => {
                operations::drop_schema(store_handler, params)?
            }
        };

        Ok(tonic::Response::new(server::Del {
            deleted_count: dropped,
        }))
    }

    #[tracing::instrument(skip_all)]
    async fn list_clients(
        &self,
        _request: tonic::Request<query::ListClients>,
    ) -> std::result::Result<tonic::Response<server::ClientList>, tonic::Status> {
        let clients = self
            .client_handler
            .list()
            .into_iter()
            .map(|client| types_client::ConnectedClient {
                address: client.address,
                time_connected: format!("{:?}", client.time_connected),
            })
            .collect();

        Ok(tonic::Response::new(server::ClientList { clients }))
    }

    #[tracing::instrument(skip_all)]
    async fn list_stores(
        &self,
        request: tonic::Request<query::ListStores>,
    ) -> std::result::Result<tonic::Response<server::StoreList>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();
        let store_list = list_stores_response(&self.runtime, metadata, params).await?;
        Ok(tonic::Response::new(store_list))
    }

    #[tracing::instrument(skip_all)]
    async fn get_store(
        &self,
        request: tonic::Request<query::GetStore>,
    ) -> std::result::Result<tonic::Response<server::StoreInfo>, tonic::Status> {
        let params = request.into_inner();
        let result = read_store_handler(&self.runtime, |store_handler| {
            operations::get_store(store_handler, params)
        })?;
        Ok(tonic::Response::new(result))
    }

    #[tracing::instrument(skip_all)]
    async fn list_store_entries(
        &self,
        request: tonic::Request<query::ListStoreEntries>,
    ) -> std::result::Result<tonic::Response<server::ListStoreEntries>, tonic::Status> {
        let params = request.into_inner();

        let result = read_store_handler(&self.runtime, |store_handler| {
            operations::list_store_entries(store_handler, params)
        })?;

        Ok(tonic::Response::new(result))
    }

    #[tracing::instrument(skip_all)]
    async fn info_server(
        &self,
        _request: tonic::Request<query::InfoServer>,
    ) -> std::result::Result<tonic::Response<server::InfoServer>, tonic::Status> {
        let version = env!("CARGO_PKG_VERSION").to_string();

        let (limit, remaining) = (
            GLOBAL_ALLOCATOR.limit() as u64,
            GLOBAL_ALLOCATOR.remaining() as u64,
        );

        let server_info = ahnlich_types::shared::info::ServerInfo {
            address: format!("{:?}", self.listener.local_addr()?),
            version,
            r#type: ahnlich_types::server_types::ServerType::Database.into(),
            limit,
            remaining,
        };

        let info_server = server::InfoServer {
            info: Some(server_info),
        };

        Ok(tonic::Response::new(info_server))
    }

    #[tracing::instrument(skip_all)]
    async fn set(
        &self,
        request: tonic::Request<query::Set>,
    ) -> std::result::Result<tonic::Response<server::Set>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let set = match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::Set,
                    params,
                    DbCommand::Set,
                    |mut client, request| async move {
                        let response = client.set(request).await?.into_inner();
                        let upsert = response.upsert.ok_or_else(|| {
                            tonic::Status::internal("forwarded Set response is missing upsert")
                        })?;
                        Ok(tonic::Response::new(upsert))
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => {
                let active_requests = store_handler.active_requests_count();
                operations::set(
                    store_handler,
                    params,
                    store_handler.parallelism_config(),
                    active_requests,
                )?
            }
        };

        Ok(tonic::Response::new(server::Set { upsert: Some(set) }))
    }

    #[tracing::instrument(skip_all)]
    async fn upsert(
        &self,
        request: tonic::Request<query::Upsert>,
    ) -> std::result::Result<tonic::Response<server::Set>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let upsert = match &self.runtime {
            StoreRuntime::Cluster(cluster) => {
                submit_db_command!(
                    cluster,
                    metadata,
                    query::Upsert,
                    params,
                    DbCommand::Upsert,
                    |mut client, request| async move {
                        let response = client.upsert(request).await?.into_inner();
                        let upsert = response.upsert.ok_or_else(|| {
                            tonic::Status::internal("forwarded Upsert response is missing upsert")
                        })?;
                        Ok(tonic::Response::new(upsert))
                    }
                )
                .await?
            }
            StoreRuntime::Standalone(store_handler) => operations::upsert(store_handler, params)?,
        };

        Ok(tonic::Response::new(server::Set {
            upsert: Some(upsert),
        }))
    }

    #[tracing::instrument(skip_all)]
    async fn cluster_info(
        &self,
        _request: tonic::Request<ClusterInfoQuery>,
    ) -> std::result::Result<tonic::Response<ClusterInfoResponse>, tonic::Status> {
        Ok(tonic::Response::new(
            cluster_info_response(self.listener.local_addr(), &self.runtime).await?,
        ))
    }

    #[tracing::instrument(skip_all)]
    async fn pipeline(
        &self,
        request: tonic::Request<pipeline::DbRequestPipeline>,
    ) -> std::result::Result<tonic::Response<pipeline::DbResponsePipeline>, tonic::Status> {
        let (metadata, _, params) = request.into_parts();

        let estimated_bytes = params.queries.len() * 1024;
        utils::allocator::check_memory_available(estimated_bytes)
            .map_err(|e| ServerError::Allocation(e.into()))?;

        let mut response_vec = Vec::with_capacity(params.queries.len());

        for pipeline_query in params.queries {
            let pipeline_query =
                ahnlich_types::unwrap_or_invalid!(pipeline_query.query, "query is required");

            match pipeline_query {
                Query::Ping(params) => {
                    match self.ping(forwarded_request(metadata.clone(), params)).await {
                        Ok(res) => response_vec.push(pipeline::db_server_response::Response::Pong(
                            res.into_inner(),
                        )),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::ListClients(params) => {
                    match self
                        .list_clients(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(
                            pipeline::db_server_response::Response::ClientList(res.into_inner()),
                        ),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::InfoServer(params) => {
                    match self
                        .info_server(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(
                            pipeline::db_server_response::Response::InfoServer(res.into_inner()),
                        ),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::ListStores(params) => {
                    match self
                        .list_stores(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(
                            pipeline::db_server_response::Response::StoreList(res.into_inner()),
                        ),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::ListStoreEntries(params) => {
                    match self
                        .list_store_entries(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(response) => response_vec.push(
                            pipeline::db_server_response::Response::ListStoreEntries(
                                response.into_inner(),
                            ),
                        ),
                        Err(error) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: error.message().to_owned(),
                                    code: error.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::DelKey(params) => match self
                    .del_key(forwarded_request(metadata.clone(), params))
                    .await
                {
                    Ok(res) => response_vec.push(pipeline::db_server_response::Response::Del(
                        res.into_inner(),
                    )),
                    Err(err) => {
                        response_vec.push(pipeline::db_server_response::Response::Error(
                            ErrorResponse {
                                message: err.message().to_string(),
                                code: err.code().into(),
                            },
                        ));
                    }
                },

                Query::DropNonLinearAlgorithmIndex(params) => {
                    match self
                        .drop_non_linear_algorithm_index(forwarded_request(
                            metadata.clone(),
                            params,
                        ))
                        .await
                    {
                        Ok(res) => response_vec.push(pipeline::db_server_response::Response::Del(
                            res.into_inner(),
                        )),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::CreateStore(params) => {
                    match self
                        .create_store(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(pipeline::db_server_response::Response::Unit(
                            res.into_inner(),
                        )),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }
                Query::GetSimN(params) => match self
                    .get_sim_n(forwarded_request(metadata.clone(), params))
                    .await
                {
                    Ok(res) => response_vec.push(pipeline::db_server_response::Response::GetSimN(
                        res.into_inner(),
                    )),
                    Err(err) => {
                        response_vec.push(pipeline::db_server_response::Response::Error(
                            ErrorResponse {
                                message: err.message().to_string(),
                                code: err.code().into(),
                            },
                        ));
                    }
                },

                Query::GetKey(params) => match self
                    .get_key(forwarded_request(metadata.clone(), params))
                    .await
                {
                    Ok(res) => response_vec.push(pipeline::db_server_response::Response::Get(
                        res.into_inner(),
                    )),
                    Err(err) => {
                        response_vec.push(pipeline::db_server_response::Response::Error(
                            ErrorResponse {
                                message: err.message().to_string(),
                                code: err.code().into(),
                            },
                        ));
                    }
                },

                Query::GetPred(params) => match self
                    .get_pred(forwarded_request(metadata.clone(), params))
                    .await
                {
                    Ok(res) => response_vec.push(pipeline::db_server_response::Response::Get(
                        res.into_inner(),
                    )),
                    Err(err) => {
                        response_vec.push(pipeline::db_server_response::Response::Error(
                            ErrorResponse {
                                message: err.message().to_string(),
                                code: err.code().into(),
                            },
                        ));
                    }
                },

                Query::CreateNonLinearAlgorithmIndex(params) => {
                    match self
                        .create_non_linear_algorithm_index(forwarded_request(
                            metadata.clone(),
                            params,
                        ))
                        .await
                    {
                        Ok(res) => response_vec.push(
                            pipeline::db_server_response::Response::CreateIndex(res.into_inner()),
                        ),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::DelPred(params) => match self
                    .del_pred(forwarded_request(metadata.clone(), params))
                    .await
                {
                    Ok(res) => response_vec.push(pipeline::db_server_response::Response::Del(
                        res.into_inner(),
                    )),
                    Err(err) => {
                        response_vec.push(pipeline::db_server_response::Response::Error(
                            ErrorResponse {
                                message: err.message().to_string(),
                                code: err.code().into(),
                            },
                        ));
                    }
                },

                Query::ClearStore(params) => {
                    match self
                        .clear_store(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(response) => {
                            response_vec.push(pipeline::db_server_response::Response::Del(
                                response.into_inner(),
                            ));
                        }
                        Err(error) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: error.message().to_owned(),
                                    code: error.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::CreatePredIndex(params) => {
                    match self
                        .create_pred_index(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(
                            pipeline::db_server_response::Response::CreateIndex(res.into_inner()),
                        ),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::Set(params) => {
                    match self.set(forwarded_request(metadata.clone(), params)).await {
                        Ok(res) => response_vec.push(pipeline::db_server_response::Response::Set(
                            res.into_inner(),
                        )),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::Upsert(params) => {
                    match self
                        .upsert(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(response) => {
                            response_vec.push(pipeline::db_server_response::Response::Set(
                                response.into_inner(),
                            ));
                        }
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::DropPredIndex(params) => {
                    match self
                        .drop_pred_index(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(pipeline::db_server_response::Response::Del(
                            res.into_inner(),
                        )),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::DropStore(params) => {
                    match self
                        .drop_store(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(pipeline::db_server_response::Response::Del(
                            res.into_inner(),
                        )),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::GetStore(params) => {
                    match self
                        .get_store(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(
                            pipeline::db_server_response::Response::StoreInfo(res.into_inner()),
                        ),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::ClusterInfo(params) => {
                    match self
                        .cluster_info(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(
                            pipeline::db_server_response::Response::ClusterInfo(res.into_inner()),
                        ),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }

                Query::DropSchema(params) => {
                    match self
                        .drop_schema(forwarded_request(metadata.clone(), params))
                        .await
                    {
                        Ok(res) => response_vec.push(pipeline::db_server_response::Response::Del(
                            res.into_inner(),
                        )),
                        Err(err) => {
                            response_vec.push(pipeline::db_server_response::Response::Error(
                                ErrorResponse {
                                    message: err.message().to_string(),
                                    code: err.code().into(),
                                },
                            ));
                        }
                    }
                }
            }
        }

        let response_vec = response_vec
            .into_iter()
            .map(|res| pipeline::DbServerResponse {
                response: Some(res),
            })
            .collect();
        Ok(tonic::Response::new(pipeline::DbResponsePipeline {
            responses: response_vec,
        }))
    }
}

#[async_trait::async_trait]
impl AhnlichServerUtils for Server {
    type PersistenceTask = StoreHandler;

    fn config(&self) -> ServerUtilsConfig<'_> {
        ServerUtilsConfig {
            service_name: SERVICE_NAME,
            persist_location: &self.config.common.persist_location,
            persistence_interval: self.config.common.persistence_interval,
            enable_mmap: self.config.common.enable_mmap,
            size_calculation_interval: self.config.common.size_calculation_interval,
            allocator_size: self.config.common.allocator_size,
            threadpool_size: self.config.common.threadpool_size,
        }
    }

    fn cancellation_token(&self) -> CancellationToken {
        self.task_manager.cancellation_token()
    }

    fn store_handler(&self) -> &Arc<Self::PersistenceTask> {
        self.runtime
            .standalone_store_handler()
            .expect("store_handler is only available in standalone mode")
    }

    fn task_manager(&self) -> Arc<TaskManager> {
        self.task_manager.clone()
    }

    fn should_spawn_persistence(&self) -> bool {
        !self.config.is_clustered()
    }

    async fn spawn_tasks_before_server(
        &self,
        task_manager: &Arc<TaskManager>,
    ) -> std::io::Result<()> {
        if let Some(cluster) = self.runtime.cluster() {
            spawn_cluster_tasks(&self.config, task_manager, cluster).await?;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            initialize_cluster_runtime(&self.config, self.listener.local_addr()?, cluster).await?;
        } else {
            use utils::size_calculation::SizeCalculation;

            let store_handler = self
                .runtime
                .standalone_store_handler()
                .expect("standalone runtime must expose store handler");
            let size_calculation_task = SizeCalculation::task(
                self.write_flag(),
                self.config.common.size_calculation_interval,
                StoresSnapshot::new(store_handler.get_stores()),
            );
            task_manager.spawn_task_loop(size_calculation_task).await;
        }
        Ok(())
    }
}

impl Server {
    /// creates a server while injecting a shutdown_token
    pub async fn new_with_config(config: &ServerConfig) -> IoResult<Self> {
        let client_handler = Arc::new(ClientHandler::new(config.common.maximum_clients));
        let listener = ListenerStreamOrAddress::new(
            format!("{}:{}", config.common.host, config.port),
            client_handler.clone(),
        )
        .await?;
        let shards = config.hnsw_counter_shard_level.resolve();
        ahnlich_similarity::hnsw::index::configure_node_counter_shards(shards);
        log::info!(
            "HNSW counter shard level {:?}: {} per-node shards",
            config.hnsw_counter_shard_level,
            shards
        );
        let int8_enabled =
            ahnlich_similarity::hnsw::index::configure_int8_traversal(!config.disable_hnsw_int8);
        log::info!(
            "HNSW traversal scoring: {}",
            if int8_enabled { "INT8" } else { "float32" }
        );
        let runtime = if config.is_clustered() {
            let cluster_client_handler = Arc::new(ClientHandler::new(1024));
            let cluster_addr = config
                .cluster_addr
                .ok_or_else(|| std::io::Error::other("cluster_addr is required in cluster mode"))?;
            let cluster_listener =
                ListenerStreamOrAddress::new(cluster_addr.to_string(), cluster_client_handler)
                    .await?;
            let service_addr = listener.local_addr()?;
            StoreRuntime::Cluster(Box::new(
                build_cluster_runtime(config, service_addr, cluster_listener).await?,
            ))
        } else {
            let write_flag = Arc::new(AtomicBool::new(false));
            let parallelism_config = crate::engine::store::ParallelismConfig::from_cli(
                config.common.threadpool_size,
                config.common.parallel_concurrency_threshold,
                config.common.parallel_batch_threshold,
            );
            let mut store_handler = StoreHandler::new(write_flag, parallelism_config);
            if let Some(persist_location) = &config.common.persist_location {
                match Persistence::load_snapshot_with_migration(
                    persist_location,
                    config.common.enable_mmap,
                    StoreHandler::load_snapshot,
                ) {
                    Err(e) => {
                        log::error!("Failed to load snapshot from persist location {e}");
                        if config.common.fail_on_startup_if_persist_load_fails {
                            return Err(std::io::Error::other(e.to_string()));
                        }
                    }
                    Ok(snapshot) => {
                        store_handler.use_snapshot(snapshot);
                    }
                }
            };
            StoreRuntime::Standalone(Arc::new(store_handler))
        };

        Ok(Self {
            listener,
            runtime,
            client_handler,
            task_manager: Arc::new(TaskManager::new()),
            config: config.clone(),
        })
    }

    pub fn client_handler(&self) -> Arc<ClientHandler> {
        Arc::clone(&self.client_handler)
    }

    pub fn local_addr(&self) -> IoResult<SocketAddr> {
        self.listener.local_addr()
    }

    pub fn cluster_local_addr(&self) -> Option<SocketAddr> {
        self.runtime.cluster_local_addr()
    }

    /// initializes a server using server configuration
    pub async fn new(config: &ServerConfig) -> IoResult<Self> {
        // Enable log and tracing
        tracer::init_log_or_trace(
            config.common.enable_tracing,
            SERVICE_NAME,
            &config.common.otel_endpoint,
            &config.common.log_level,
        );
        Self::new_with_config(config).await
    }
}

#[async_trait::async_trait]
impl BlockingTask for Server {
    fn task_name(&self) -> String {
        "ahnlich-db".to_string()
    }

    async fn run(
        mut self,
        shutdown_signal: std::pin::Pin<Box<dyn Future<Output = ()> + Send + Sync + 'static>>,
    ) {
        let listener_stream = if let ListenerStreamOrAddress::ListenerStream(stream) = self.listener
        {
            stream.with_tcp_nodelay()
        } else {
            log::error!("listener must be of type listener stream");
            panic!("listener must be of type listener stream")
        };
        let max_message_size = self.config.common.message_size;
        let enable_auth = self.config.common.enable_auth;
        let auth_config_path = self.config.common.auth_config.clone();
        let tls_cert = self.config.common.tls_cert.clone();
        let tls_key = self.config.common.tls_key.clone();

        self.listener = ListenerStreamOrAddress::Address(
            listener_stream
                .as_ref()
                .local_addr()
                .expect("Could not get local address"),
        );

        let db_service = DbServiceServer::new(self).max_decoding_message_size(max_message_size);

        let mut server_builder = tonic::transport::Server::builder();

        if enable_auth {
            let cert_path = tls_cert
                .as_ref()
                .expect("TLS cert required when auth is enabled");
            let key_path = tls_key
                .as_ref()
                .expect("TLS key required when auth is enabled");

            let tls_config =
                load_tls_config(cert_path, key_path).expect("Failed to load TLS configuration");

            server_builder = tonic::transport::Server::builder()
                .tls_config(tls_config)
                .expect("Failed to configure TLS");

            log::info!("TLS enabled for DB server");
        }

        let auth_interceptor = if enable_auth {
            let config_path = auth_config_path
                .as_ref()
                .expect("Auth config required when auth is enabled");

            let auth_config = Arc::new(
                AuthConfig::from_file(config_path).expect("Failed to load auth configuration"),
            );

            log::info!("Authentication enabled for DB server");
            Some(AuthInterceptor::new(auth_config))
        } else {
            log::info!("Authentication disabled for DB server");
            None
        };

        #[allow(clippy::result_large_err)]
        let service = tonic::codegen::InterceptedService::new(db_service, move |req| {
            if let Some(ref interceptor) = auth_interceptor {
                interceptor.intercept(req)
            } else {
                Ok(req)
            }
        });

        let _ = server_builder
            .trace_fn(trace_with_parent)
            .add_service(service)
            .serve_with_incoming_shutdown(listener_stream, shutdown_signal)
            .await;
    }
}
