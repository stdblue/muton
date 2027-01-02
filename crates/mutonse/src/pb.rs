//! Pure-Rust protobuf & tonic gRPC definitions wire-compatible with `proto/mutonse.proto`.
//! Avoids requiring an external `protoc` binary at build time.

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ServiceEntry {
    #[prost(string, tag = "1")]
    pub service_name: String,
    #[prost(string, tag = "2")]
    pub endpoint: String,
    #[prost(string, tag = "3")]
    pub owner_engine_id: String,
    #[prost(bool, tag = "4")]
    pub unregister: bool,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct LeavePeerRequest {
    #[prost(string, tag = "1")]
    pub leaving_engine_id: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct HandshakeRequest {
    #[prost(string, tag = "1")]
    pub client_engine_id: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct HandshakeResponse {
    #[prost(string, tag = "1")]
    pub engine_id: String,
    #[prost(string, tag = "2")]
    pub version: String,
    #[prost(message, repeated, tag = "3")]
    pub services: Vec<ServiceEntry>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GetPublicRequest {
    #[prost(string, tag = "1")]
    pub namespace_prefix: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ObjectEntry {
    #[prost(string, tag = "1")]
    pub path: String,
    #[prost(message, optional, tag = "2")]
    pub value: Option<ValueProto>,
    #[prost(bool, tag = "3")]
    pub is_shared: bool,
    #[prost(uint64, tag = "4")]
    pub hlc: u64,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ObjectSnapshot {
    #[prost(string, tag = "1")]
    pub engine_id: String,
    #[prost(message, repeated, tag = "2")]
    pub entries: Vec<ObjectEntry>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct PutObjectRequest {
    #[prost(string, tag = "1")]
    pub sender_engine_id: String,
    #[prost(string, tag = "2")]
    pub path: String,
    #[prost(message, optional, tag = "3")]
    pub value: Option<ValueProto>,
    #[prost(uint64, tag = "4")]
    pub hlc: u64,
    #[prost(uint64, tag = "5")]
    pub expected_etag: u64,
    #[prost(bool, tag = "6")]
    pub is_delete: bool,
    /// 0 = None, 1 = Freeze, 2 = Unfreeze
    #[prost(uint32, tag = "7")]
    pub freeze_op: u32,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct PutObjectResponse {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub error: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct JoinMeshRequest {
    #[prost(string, tag = "1")]
    pub client_engine_id: String,
    #[prost(string, tag = "2")]
    pub namespace_prefix: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct MeshEvent {
    #[prost(string, tag = "1")]
    pub origin_engine_id: String,
    #[prost(string, tag = "2")]
    pub path: String,
    #[prost(message, optional, tag = "3")]
    pub value: Option<ValueProto>,
    #[prost(message, optional, tag = "4")]
    pub service: Option<ServiceEntry>,
    #[prost(bool, tag = "5")]
    pub is_shared: bool,
    #[prost(bool, tag = "6")]
    pub is_delete: bool,
    #[prost(uint64, tag = "7")]
    pub hlc: u64,
    /// 0 = None, 1 = Freeze, 2 = Unfreeze
    #[prost(uint32, tag = "8")]
    pub freeze_op: u32,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct CallMessageRequest {
    #[prost(string, tag = "1")]
    pub sender_engine_id: String,
    #[prost(string, tag = "2")]
    pub target_path: String,
    #[prost(string, tag = "3")]
    pub selector: String,
    #[prost(message, repeated, tag = "4")]
    pub args: Vec<ValueProto>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct CallMessageResponse {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(message, optional, tag = "2")]
    pub result: Option<ValueProto>,
    #[prost(string, tag = "3")]
    pub error: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ExecSnippetRequest {
    #[prost(string, tag = "1")]
    pub source: String,
    #[prost(bool, tag = "2")]
    pub interactive: bool,
    #[prost(bool, tag = "3")]
    pub oneshot: bool,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ExecSnippetResponse {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub stdout: String,
    #[prost(string, tag = "3")]
    pub stderr: String,
    #[prost(string, tag = "4")]
    pub anonymous_path: String,
    #[prost(message, optional, tag = "5")]
    pub anonymous_value: Option<ValueProto>,
    #[prost(string, tag = "6")]
    pub error: String,
    #[prost(bool, tag = "7")]
    pub oneshot: bool,
    /// Code of `muton.process:exit`, 0 if the script ended normally (ADR-029).
    #[prost(uint32, tag = "8")]
    pub exit_code: u32,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ExecCommandRequest {
    #[prost(string, tag = "1")]
    pub command: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ExecCommandResponse {
    #[prost(bool, tag = "1")]
    pub ok: bool,
    #[prost(string, tag = "2")]
    pub output: String,
    #[prost(string, tag = "3")]
    pub error: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct PersistedObjectEntry {
    #[prost(string, tag = "1")]
    pub path: String,
    #[prost(message, optional, tag = "2")]
    pub value: Option<ValueProto>,
    /// 0 = Private, 1 = Protected, 2 = Public
    #[prost(uint32, tag = "3")]
    pub visibility: u32,
    /// Value in the notation of `MUTON_TEXT_V1`, used instead of `value` for deeply nested arrays.
    #[prost(string, tag = "4")]
    pub value_text: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TypedPath {
    #[prost(string, tag = "1")]
    pub path: String,
    #[prost(string, tag = "2")]
    pub type_name: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct SourceItem {
    #[prost(string, tag = "1")]
    pub owner: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub source: String,
    #[prost(uint32, tag = "4")]
    pub line: u32,
    #[prost(uint32, tag = "5")]
    pub column: u32,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct DefinitionSource {
    #[prost(string, tag = "1")]
    pub boundary: String,
    #[prost(string, tag = "2")]
    pub source_path: String,
    #[prost(string, repeated, tag = "3")]
    pub preamble: Vec<String>,
    #[prost(message, repeated, tag = "4")]
    pub items: Vec<SourceItem>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct PersistedImport {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub base_dir: String,
    #[prost(bool, tag = "3")]
    pub optional: bool,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct RootStateSnapshot {
    #[prost(uint32, tag = "1")]
    pub format_version: u32,
    #[prost(string, tag = "2")]
    pub engine_id: String,
    #[prost(message, repeated, tag = "3")]
    pub objects: Vec<PersistedObjectEntry>,
    #[prost(string, repeated, tag = "4")]
    pub public_namespaces: Vec<String>,
    #[prost(string, repeated, tag = "5")]
    pub const_paths: Vec<String>,
    #[prost(string, repeated, tag = "6")]
    pub strict_paths: Vec<String>,
    #[prost(string, repeated, tag = "7")]
    pub frozen_paths: Vec<String>,
    #[prost(message, repeated, tag = "8")]
    pub member_types: Vec<TypedPath>,
    #[prost(message, repeated, tag = "9")]
    pub contract_fields: Vec<TypedPath>,
    #[prost(string, repeated, tag = "10")]
    pub declared_boundaries: Vec<String>,
    #[prost(string, repeated, tag = "11")]
    pub shared_namespaces: Vec<String>,
    #[prost(message, repeated, tag = "12")]
    pub definitions: Vec<DefinitionSource>,
    #[prost(uint64, tag = "13")]
    pub next_script_id: u64,
    #[prost(uint64, tag = "14")]
    pub next_anonymous_id: u64,
    #[prost(string, repeated, tag = "15")]
    pub engine_roots: Vec<String>,
    #[prost(string, repeated, tag = "16")]
    pub shared_roots: Vec<String>,
    #[prost(message, repeated, tag = "17")]
    pub imports: Vec<PersistedImport>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ValueList {
    #[prost(message, repeated, tag = "1")]
    pub items: Vec<ValueProto>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ValueProto {
    #[prost(oneof = "value_proto::Kind", tags = "1, 2, 3, 4, 5, 6, 7, 8")]
    pub kind: Option<value_proto::Kind>,
}

pub mod value_proto {
    #[derive(Clone, PartialEq, ::prost::Oneof)]
    pub enum Kind {
        #[prost(int64, tag = "1")]
        IntVal(i64),
        #[prost(double, tag = "2")]
        FloatVal(f64),
        #[prost(string, tag = "3")]
        StringVal(String),
        #[prost(bool, tag = "4")]
        BoolVal(bool),
        #[prost(bool, tag = "5")]
        NullVal(bool),
        #[prost(message, tag = "6")]
        ArrayVal(super::ValueList),
        #[prost(bytes = "vec", tag = "7")]
        BytesVal(Vec<u8>),
        #[prost(uint32, tag = "8")]
        ByteVal(u32),
    }
}

pub mod mutonse_mesh_client {
    #![allow(unused_variables, dead_code, missing_docs)]
    use tonic::codegen::*;

    #[derive(Debug, Clone)]
    pub struct MutonseMeshClient<T> {
        inner: tonic::client::Grpc<T>,
    }

    impl MutonseMeshClient<tonic::transport::Channel> {
        pub async fn connect<D>(dst: D) -> Result<Self, tonic::transport::Error>
        where
            D: TryInto<tonic::transport::Endpoint>,
            D::Error: Into<StdError>,
        {
            let conn = tonic::transport::Endpoint::new(dst)?.connect().await?;
            Ok(Self::new(conn))
        }
    }

    impl<T> MutonseMeshClient<T>
    where
        T: tonic::client::GrpcService<tonic::body::BoxBody>,
        T::Error: Into<StdError>,
        T::ResponseBody: Body<Data = Bytes> + Send + 'static,
        <T::ResponseBody as Body>::Error: Into<StdError> + Send,
    {
        pub fn new(inner: T) -> Self {
            Self {
                inner: tonic::client::Grpc::new(inner),
            }
        }

        pub async fn handshake(
            &mut self,
            request: impl tonic::IntoRequest<super::HandshakeRequest>,
        ) -> Result<tonic::Response<super::HandshakeResponse>, tonic::Status> {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::unknown(format!("Service was not ready: {}", e.into()))
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path = http::uri::PathAndQuery::from_static("/mutonse.v1.MutonseMesh/Handshake");
            self.inner.unary(request.into_request(), path, codec).await
        }

        pub async fn get_public_objects(
            &mut self,
            request: impl tonic::IntoRequest<super::GetPublicRequest>,
        ) -> Result<tonic::Response<super::ObjectSnapshot>, tonic::Status> {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::unknown(format!("Service was not ready: {}", e.into()))
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path =
                http::uri::PathAndQuery::from_static("/mutonse.v1.MutonseMesh/GetPublicObjects");
            self.inner.unary(request.into_request(), path, codec).await
        }

        pub async fn put_object(
            &mut self,
            request: impl tonic::IntoRequest<super::PutObjectRequest>,
        ) -> Result<tonic::Response<super::PutObjectResponse>, tonic::Status> {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::unknown(format!("Service was not ready: {}", e.into()))
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path = http::uri::PathAndQuery::from_static("/mutonse.v1.MutonseMesh/PutObject");
            self.inner.unary(request.into_request(), path, codec).await
        }

        pub async fn join_mesh(
            &mut self,
            request: impl tonic::IntoRequest<super::JoinMeshRequest>,
        ) -> Result<tonic::Response<tonic::codec::Streaming<super::MeshEvent>>, tonic::Status>
        {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::unknown(format!("Service was not ready: {}", e.into()))
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path = http::uri::PathAndQuery::from_static("/mutonse.v1.MutonseMesh/JoinMesh");
            self.inner
                .server_streaming(request.into_request(), path, codec)
                .await
        }

        pub async fn call_message(
            &mut self,
            request: impl tonic::IntoRequest<super::CallMessageRequest>,
        ) -> Result<tonic::Response<super::CallMessageResponse>, tonic::Status> {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::unknown(format!("Service was not ready: {}", e.into()))
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path =
                http::uri::PathAndQuery::from_static("/mutonse.v1.MutonseMesh/CallMessage");
            self.inner.unary(request.into_request(), path, codec).await
        }

        pub async fn announce_service(
            &mut self,
            request: impl tonic::IntoRequest<super::ServiceEntry>,
        ) -> Result<tonic::Response<super::PutObjectResponse>, tonic::Status> {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::unknown(format!("Service was not ready: {}", e.into()))
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path =
                http::uri::PathAndQuery::from_static("/mutonse.v1.MutonseMesh/AnnounceService");
            self.inner.unary(request.into_request(), path, codec).await
        }

        pub async fn leave_peer(
            &mut self,
            request: impl tonic::IntoRequest<super::LeavePeerRequest>,
        ) -> Result<tonic::Response<super::PutObjectResponse>, tonic::Status> {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::unknown(format!("Service was not ready: {}", e.into()))
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path = http::uri::PathAndQuery::from_static("/mutonse.v1.MutonseMesh/LeavePeer");
            self.inner.unary(request.into_request(), path, codec).await
        }

        pub async fn exec_snippet(
            &mut self,
            request: impl tonic::IntoRequest<super::ExecSnippetRequest>,
        ) -> Result<tonic::Response<super::ExecSnippetResponse>, tonic::Status> {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::unknown(format!("Service was not ready: {}", e.into()))
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path =
                http::uri::PathAndQuery::from_static("/mutonse.v1.MutonseMesh/ExecSnippet");
            self.inner.unary(request.into_request(), path, codec).await
        }

        pub async fn exec_command(
            &mut self,
            request: impl tonic::IntoRequest<super::ExecCommandRequest>,
        ) -> Result<tonic::Response<super::ExecCommandResponse>, tonic::Status> {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::unknown(format!("Service was not ready: {}", e.into()))
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path =
                http::uri::PathAndQuery::from_static("/mutonse.v1.MutonseMesh/ExecCommand");
            self.inner.unary(request.into_request(), path, codec).await
        }
    }
}

pub mod mutonse_mesh_server {
    #![allow(unused_variables, dead_code, missing_docs)]
    use tonic::codegen::*;

    #[async_trait]
    pub trait MutonseMesh: Send + Sync + 'static {
        async fn handshake(
            &self,
            request: tonic::Request<super::HandshakeRequest>,
        ) -> Result<tonic::Response<super::HandshakeResponse>, tonic::Status>;

        async fn get_public_objects(
            &self,
            request: tonic::Request<super::GetPublicRequest>,
        ) -> Result<tonic::Response<super::ObjectSnapshot>, tonic::Status>;

        async fn put_object(
            &self,
            request: tonic::Request<super::PutObjectRequest>,
        ) -> Result<tonic::Response<super::PutObjectResponse>, tonic::Status>;

        type JoinMeshStream: tonic::codegen::tokio_stream::Stream<
                Item = Result<super::MeshEvent, tonic::Status>,
            > + Send
            + 'static;

        async fn join_mesh(
            &self,
            request: tonic::Request<super::JoinMeshRequest>,
        ) -> Result<tonic::Response<Self::JoinMeshStream>, tonic::Status>;

        async fn call_message(
            &self,
            request: tonic::Request<super::CallMessageRequest>,
        ) -> Result<tonic::Response<super::CallMessageResponse>, tonic::Status>;

        async fn announce_service(
            &self,
            request: tonic::Request<super::ServiceEntry>,
        ) -> Result<tonic::Response<super::PutObjectResponse>, tonic::Status>;

        async fn leave_peer(
            &self,
            request: tonic::Request<super::LeavePeerRequest>,
        ) -> Result<tonic::Response<super::PutObjectResponse>, tonic::Status>;

        async fn exec_snippet(
            &self,
            request: tonic::Request<super::ExecSnippetRequest>,
        ) -> Result<tonic::Response<super::ExecSnippetResponse>, tonic::Status>;

        async fn exec_command(
            &self,
            request: tonic::Request<super::ExecCommandRequest>,
        ) -> Result<tonic::Response<super::ExecCommandResponse>, tonic::Status>;
    }

    #[derive(Debug)]
    pub struct MutonseMeshServer<T: MutonseMesh> {
        inner: Arc<T>,
    }

    impl<T: MutonseMesh> Clone for MutonseMeshServer<T> {
        fn clone(&self) -> Self {
            Self {
                inner: Arc::clone(&self.inner),
            }
        }
    }

    impl<T: MutonseMesh> MutonseMeshServer<T> {
        pub fn new(inner: T) -> Self {
            Self {
                inner: Arc::new(inner),
            }
        }
    }

    impl<T: MutonseMesh> tonic::server::NamedService for MutonseMeshServer<T> {
        const NAME: &'static str = "mutonse.v1.MutonseMesh";
    }

    impl<T, B> tonic::codegen::Service<http::Request<B>> for MutonseMeshServer<T>
    where
        T: MutonseMesh,
        B: Body + Send + 'static,
        B::Error: Into<StdError> + Send + 'static,
    {
        type Response = http::Response<tonic::body::BoxBody>;
        type Error = std::convert::Infallible;
        type Future = BoxFuture<Self::Response, Self::Error>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: http::Request<B>) -> Self::Future {
            match req.uri().path() {
                "/mutonse.v1.MutonseMesh/Handshake" => {
                    struct HandshakeSvc<T: MutonseMesh>(Arc<T>);
                    impl<T: MutonseMesh> tonic::server::UnaryService<super::HandshakeRequest>
                        for HandshakeSvc<T>
                    {
                        type Response = super::HandshakeResponse;
                        type Future = BoxFuture<tonic::Response<Self::Response>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::HandshakeRequest>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.handshake(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.unary(HandshakeSvc(inner), req).await)
                    })
                }
                "/mutonse.v1.MutonseMesh/GetPublicObjects" => {
                    struct GetPublicSvc<T: MutonseMesh>(Arc<T>);
                    impl<T: MutonseMesh> tonic::server::UnaryService<super::GetPublicRequest>
                        for GetPublicSvc<T>
                    {
                        type Response = super::ObjectSnapshot;
                        type Future = BoxFuture<tonic::Response<Self::Response>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::GetPublicRequest>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.get_public_objects(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.unary(GetPublicSvc(inner), req).await)
                    })
                }
                "/mutonse.v1.MutonseMesh/PutObject" => {
                    struct PutObjectSvc<T: MutonseMesh>(Arc<T>);
                    impl<T: MutonseMesh> tonic::server::UnaryService<super::PutObjectRequest>
                        for PutObjectSvc<T>
                    {
                        type Response = super::PutObjectResponse;
                        type Future = BoxFuture<tonic::Response<Self::Response>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::PutObjectRequest>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.put_object(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.unary(PutObjectSvc(inner), req).await)
                    })
                }
                "/mutonse.v1.MutonseMesh/JoinMesh" => {
                    struct JoinMeshSvc<T: MutonseMesh>(Arc<T>);
                    impl<T: MutonseMesh>
                        tonic::server::ServerStreamingService<super::JoinMeshRequest>
                        for JoinMeshSvc<T>
                    {
                        type Response = super::MeshEvent;
                        type ResponseStream = T::JoinMeshStream;
                        type Future =
                            BoxFuture<tonic::Response<Self::ResponseStream>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::JoinMeshRequest>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.join_mesh(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.server_streaming(JoinMeshSvc(inner), req).await)
                    })
                }
                "/mutonse.v1.MutonseMesh/CallMessage" => {
                    struct CallMessageSvc<T: MutonseMesh>(Arc<T>);
                    impl<T: MutonseMesh> tonic::server::UnaryService<super::CallMessageRequest>
                        for CallMessageSvc<T>
                    {
                        type Response = super::CallMessageResponse;
                        type Future = BoxFuture<tonic::Response<Self::Response>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::CallMessageRequest>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.call_message(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.unary(CallMessageSvc(inner), req).await)
                    })
                }
                "/mutonse.v1.MutonseMesh/AnnounceService" => {
                    struct AnnounceSvc<T: MutonseMesh>(Arc<T>);
                    impl<T: MutonseMesh> tonic::server::UnaryService<super::ServiceEntry>
                        for AnnounceSvc<T>
                    {
                        type Response = super::PutObjectResponse;
                        type Future = BoxFuture<tonic::Response<Self::Response>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::ServiceEntry>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.announce_service(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.unary(AnnounceSvc(inner), req).await)
                    })
                }
                "/mutonse.v1.MutonseMesh/LeavePeer" => {
                    struct LeavePeerSvc<T: MutonseMesh>(Arc<T>);
                    impl<T: MutonseMesh> tonic::server::UnaryService<super::LeavePeerRequest>
                        for LeavePeerSvc<T>
                    {
                        type Response = super::PutObjectResponse;
                        type Future = BoxFuture<tonic::Response<Self::Response>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::LeavePeerRequest>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.leave_peer(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.unary(LeavePeerSvc(inner), req).await)
                    })
                }
                "/mutonse.v1.MutonseMesh/ExecSnippet" => {
                    struct ExecSnippetSvc<T: MutonseMesh>(Arc<T>);
                    impl<T: MutonseMesh> tonic::server::UnaryService<super::ExecSnippetRequest>
                        for ExecSnippetSvc<T>
                    {
                        type Response = super::ExecSnippetResponse;
                        type Future = BoxFuture<tonic::Response<Self::Response>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::ExecSnippetRequest>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.exec_snippet(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.unary(ExecSnippetSvc(inner), req).await)
                    })
                }
                "/mutonse.v1.MutonseMesh/ExecCommand" => {
                    struct ExecCommandSvc<T: MutonseMesh>(Arc<T>);
                    impl<T: MutonseMesh> tonic::server::UnaryService<super::ExecCommandRequest>
                        for ExecCommandSvc<T>
                    {
                        type Response = super::ExecCommandResponse;
                        type Future = BoxFuture<tonic::Response<Self::Response>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::ExecCommandRequest>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.exec_command(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.unary(ExecCommandSvc(inner), req).await)
                    })
                }
                _ => Box::pin(async move {
                    Ok(http::Response::builder()
                        .status(200)
                        .header("grpc-status", "12")
                        .header("content-type", "application/grpc")
                        .body(tonic::body::empty_body())
                        .unwrap())
                }),
            }
        }
    }
}

// ----------------------------------------------------------------------------
// Minimal `MutonPlugin` client & server (single `CallMessage` RPC)
// ----------------------------------------------------------------------------

pub mod muton_plugin_client {
    #![allow(unused_variables, dead_code, missing_docs)]
    use tonic::codegen::*;

    #[derive(Debug, Clone)]
    pub struct MutonPluginClient<T> {
        inner: tonic::client::Grpc<T>,
    }

    impl MutonPluginClient<tonic::transport::Channel> {
        pub async fn connect<D>(dst: D) -> Result<Self, tonic::transport::Error>
        where
            D: TryInto<tonic::transport::Endpoint>,
            D::Error: Into<StdError>,
        {
            let conn = tonic::transport::Endpoint::new(dst)?.connect().await?;
            Ok(Self::new(conn))
        }
    }

    impl<T> MutonPluginClient<T>
    where
        T: tonic::client::GrpcService<tonic::body::BoxBody>,
        T::Error: Into<StdError>,
        T::ResponseBody: Body<Data = Bytes> + Send + 'static,
        <T::ResponseBody as Body>::Error: Into<StdError> + Send,
    {
        pub fn new(inner: T) -> Self {
            Self {
                inner: tonic::client::Grpc::new(inner),
            }
        }

        pub async fn call_message(
            &mut self,
            request: impl tonic::IntoRequest<super::CallMessageRequest>,
        ) -> std::result::Result<tonic::Response<super::CallMessageResponse>, tonic::Status> {
            self.inner.ready().await.map_err(|e| {
                tonic::Status::new(
                    tonic::Code::Unknown,
                    format!("Service was not ready: {}", e.into()),
                )
            })?;
            let codec = tonic::codec::ProstCodec::default();
            let path =
                http::uri::PathAndQuery::from_static("/mutonse.v1.MutonPlugin/CallMessage");
            let mut req = request.into_request();
            req.extensions_mut()
                .insert(GrpcMethod::new("mutonse.v1.MutonPlugin", "CallMessage"));
            self.inner.unary(req, path, codec).await
        }
    }
}

pub mod muton_plugin_server {
    #![allow(unused_variables, dead_code, missing_docs)]
    use std::sync::Arc;
    use std::task::{Context, Poll};
    use tonic::codegen::*;

    #[tonic::async_trait]
    pub trait MutonPlugin: Send + Sync + 'static {
        async fn call_message(
            &self,
            request: tonic::Request<super::CallMessageRequest>,
        ) -> std::result::Result<tonic::Response<super::CallMessageResponse>, tonic::Status>;
    }

    #[derive(Debug)]
    pub struct MutonPluginServer<T: MutonPlugin> {
        inner: Arc<T>,
    }

    impl<T: MutonPlugin> Clone for MutonPluginServer<T> {
        fn clone(&self) -> Self {
            Self {
                inner: Arc::clone(&self.inner),
            }
        }
    }

    impl<T: MutonPlugin> MutonPluginServer<T> {
        pub fn new(inner: T) -> Self {
            Self {
                inner: Arc::new(inner),
            }
        }
    }

    impl<T: MutonPlugin> tonic::server::NamedService for MutonPluginServer<T> {
        const NAME: &'static str = "mutonse.v1.MutonPlugin";
    }

    impl<T, B> tonic::codegen::Service<http::Request<B>> for MutonPluginServer<T>
    where
        T: MutonPlugin,
        B: Body + Send + 'static,
        B::Error: Into<StdError> + Send + 'static,
    {
        type Response = http::Response<tonic::body::BoxBody>;
        type Error = std::convert::Infallible;
        type Future = BoxFuture<Self::Response, Self::Error>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: http::Request<B>) -> Self::Future {
            match req.uri().path() {
                "/mutonse.v1.MutonPlugin/CallMessage" => {
                    struct CallSvc<T: MutonPlugin>(Arc<T>);
                    impl<T: MutonPlugin> tonic::server::UnaryService<super::CallMessageRequest>
                        for CallSvc<T>
                    {
                        type Response = super::CallMessageResponse;
                        type Future = BoxFuture<tonic::Response<Self::Response>, tonic::Status>;
                        fn call(
                            &mut self,
                            request: tonic::Request<super::CallMessageRequest>,
                        ) -> Self::Future {
                            let inner = Arc::clone(&self.0);
                            Box::pin(async move { inner.call_message(request).await })
                        }
                    }
                    let inner = Arc::clone(&self.inner);
                    Box::pin(async move {
                        let codec = tonic::codec::ProstCodec::default();
                        let mut grpc = tonic::server::Grpc::new(codec);
                        Ok(grpc.unary(CallSvc(inner), req).await)
                    })
                }
                _ => Box::pin(async move {
                    Ok(http::Response::builder()
                        .status(200)
                        .header("grpc-status", "12")
                        .header("content-type", "application/grpc")
                        .body(tonic::body::empty_body())
                        .unwrap())
                }),
            }
        }
    }
}
