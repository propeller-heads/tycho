//! Message types of `proto/foreign_events.proto`.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, ::prost::Enumeration)]
#[repr(i32)]
pub enum EventKind {
    Unspecified = 0,
    Initialize = 1,
    Swap = 2,
    ModifyLiquidity = 3,
    ProtocolFeeUpdated = 4,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ForeignLog {
    #[prost(string, tag = "1")]
    pub pool_id: ::prost::alloc::string::String,
    #[prost(enumeration = "EventKind", tag = "2")]
    pub kind: i32,
    #[prost(bytes = "vec", tag = "3")]
    pub emitter: ::prost::alloc::vec::Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    pub tx_hash: ::prost::alloc::vec::Vec<u8>,
    #[prost(uint64, tag = "5")]
    pub ordinal: u64,
    #[prost(int32, tag = "6")]
    pub tick_lower: i32,
    #[prost(int32, tag = "7")]
    pub tick_upper: i32,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ForeignLogs {
    #[prost(message, repeated, tag = "1")]
    pub logs: ::prost::alloc::vec::Vec<ForeignLog>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Attribute {
    #[prost(string, tag = "1")]
    pub name: ::prost::alloc::string::String,
    #[prost(bytes = "vec", tag = "2")]
    pub value: ::prost::alloc::vec::Vec<u8>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TokenBalance {
    #[prost(bytes = "vec", tag = "1")]
    pub token: ::prost::alloc::vec::Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub balance: ::prost::alloc::vec::Vec<u8>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct PoolCorrection {
    #[prost(string, tag = "1")]
    pub pool_id: ::prost::alloc::string::String,
    #[prost(uint64, tag = "2")]
    pub first_foreign_block: u64,
    #[prost(uint64, tag = "3")]
    pub initialize_logs: u64,
    #[prost(uint64, tag = "4")]
    pub swap_logs: u64,
    #[prost(uint64, tag = "5")]
    pub modify_liquidity_logs: u64,
    #[prost(uint64, tag = "6")]
    pub protocol_fee_updated_logs: u64,
    #[prost(message, repeated, tag = "7")]
    pub attributes: ::prost::alloc::vec::Vec<Attribute>,
    #[prost(string, repeated, tag = "8")]
    pub deleted_attributes: ::prost::alloc::vec::Vec<::prost::alloc::string::String>,
    #[prost(message, repeated, tag = "9")]
    pub balances: ::prost::alloc::vec::Vec<TokenBalance>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Corrections {
    #[prost(message, repeated, tag = "1")]
    pub pools: ::prost::alloc::vec::Vec<PoolCorrection>,
    #[prost(bytes = "vec", tag = "2")]
    pub block_hash: ::prost::alloc::vec::Vec<u8>,
}
