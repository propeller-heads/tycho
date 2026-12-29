import json

import pytest
from hexbytes import HexBytes
from pydantic import ValidationError

from tycho_indexer_client.dto import (
    BlockChanges,
    Chain,
    ContractId,
    ContractStateParams,
    ProtocolStateParams,
    CustomChain,
    ExtractorIdentity,
    FeedMessage,
    SynchronizerState,
    SynchronizerStateEnum,
    Header,
    ProtocolComponentsResponse,
)


def test_decode_snapshot(asset_dir):
    with (asset_dir / "snapshot.json").open("r") as fp:
        data = json.load(fp)

    msg = FeedMessage(**data)

    assert msg.sync_states["uniswap_v2"] == SynchronizerState(
        status=SynchronizerStateEnum.ready,
        header=Header(
            number=20440688,
            hash="0xc30593d774626d6175394d7d33c74bd40e7ddd2d2891eab0cc54032eafe15b98",
            parent_hash="0x954db41ab1ef9c32457b52c170d83f71f82a065ba0b4eeda8efb2da4b9e18162",
            revert=False,
        ),
    )


def test_decode_deltas(asset_dir):
    with (asset_dir / "deltas.json").open("r") as fp:
        data = json.load(fp)

    msg = FeedMessage(**data)

    assert msg.sync_states["uniswap_v2"] == SynchronizerState(
        status=SynchronizerStateEnum.ready,
        header=Header(
            number=20440962,
            hash="0x00d378b96546bc5ec4c64e225d2bb716867fd837d309bc79c5db321ecb1357ae",
            parent_hash="0x05d53b6b3b127ae642c409aeda425de3e5e3e444109d26cc54ca740be9a60316",
            revert=False,
        ),
    )


def test_decode_deltas_pause_fields(asset_dir):
    with (asset_dir / "deltas.json").open("r") as fp:
        data = json.load(fp)

    deltas = FeedMessage(**data).state_msgs["uniswap_v2"].deltas

    assert deltas.paused_components == {"0xbf16540c857b4e32ce6c37d2f7725c8eec869b8b"}
    assert deltas.unpaused_components == {"0x844a5ccdc91e604f55085adfc02e4d52c8227099"}


def test_decode_deltas_without_pause_fields(asset_dir):
    with (asset_dir / "deltas.json").open("r") as fp:
        data = json.load(fp)
    raw_deltas = data["state_msgs"]["uniswap_v2"]["deltas"]
    del raw_deltas["paused_components"]
    del raw_deltas["unpaused_components"]

    deltas = FeedMessage(**data).state_msgs["uniswap_v2"].deltas

    assert deltas.paused_components == set()
    assert deltas.unpaused_components == set()


def test_decode_deltas_instance(asset_dir):
    with (asset_dir / "deltas.json").open("r") as fp:
        data = json.load(fp)

    deltas = FeedMessage(**data).state_msgs["uniswap_v2"].deltas

    assert deltas.instance == "v1.2.0"
    assert BlockChanges(**deltas.dict()).instance == "v1.2.0"


def test_decode_deltas_without_instance(asset_dir):
    with (asset_dir / "deltas.json").open("r") as fp:
        data = json.load(fp)
    del data["state_msgs"]["uniswap_v2"]["deltas"]["instance"]

    deltas = FeedMessage(**data).state_msgs["uniswap_v2"].deltas

    assert deltas.instance is None


def test_decode_protocol_components_paused_ids(asset_dir):
    with (asset_dir / "rpc" / "protocol_components.json").open("r") as fp:
        data = json.load(fp)

    response = ProtocolComponentsResponse(**data)

    assert response.paused_component_ids == ["0xb4e16d0168e52d35cacd2c6185b44281ec28c9dc"]


def test_decode_protocol_components_without_paused_ids(asset_dir):
    with (asset_dir / "rpc" / "protocol_components.json").open("r") as fp:
        data = json.load(fp)
    del data["paused_component_ids"]

    response = ProtocolComponentsResponse(**data)

    assert response.paused_component_ids == []


# JSON shaped exactly as Tycho serialises `Chain::Custom("name")`: externally tagged with the chain
# name as a string. If the Rust wire format changes, this fixture must change with it.
CUSTOM_CHAIN_JSON = {"custom": "testchain"}


def test_decode_extractor_identity_known_chain():
    # Known chains serialise as a bare lowercase string.
    ident = ExtractorIdentity(chain="ethereum", name="uniswap_v2")

    assert ident.chain == Chain.ethereum


def test_decode_extractor_identity_arc_round_trip():
    ident = ExtractorIdentity(chain="arc", name="uniswap_v4")

    assert ident.chain == Chain.arc
    assert ident.json() == '{"chain": "arc", "name": "uniswap_v4"}'
    assert ExtractorIdentity.parse_raw(ident.json()) == ident


def test_decode_extractor_identity_custom_chain():
    ident = ExtractorIdentity(chain=CUSTOM_CHAIN_JSON, name="my_extractor")

    assert isinstance(ident.chain, CustomChain)
    assert ident.chain == CustomChain(name="testchain")
    assert ident.chain.name == "testchain"
    assert str(ident.chain) == "testchain"


def test_decode_contract_state_params_backward_compatibility():
    data_new = {"protocol_system": "vm:balancer_v2", "contract_ids": ['0xba12222222228d8ba445958a75a0704d566bf2c8', '0xe96a45f66bdda121b24f0a861372a72e8889523d']}
    msg_new = ContractStateParams(**data_new)
    
    data_old = {"protocol_system": "vm:balancer_v2", "contract_ids": [ContractId(chain=Chain.ethereum, address=HexBytes('0xba12222222228d8ba445958a75a0704d566bf2c8')), ContractId(chain=Chain.ethereum, address=HexBytes('0xe96a45f66bdda121b24f0a861372a72e8889523d'))]}
    msg_old = ContractStateParams(**data_old)

    assert msg_new == ContractStateParams(
        protocol_system="vm:balancer_v2",
        contract_ids = ['0xba12222222228d8ba445958a75a0704d566bf2c8', '0xe96a45f66bdda121b24f0a861372a72e8889523d'])
    assert msg_old == ContractStateParams(
        protocol_system="vm:balancer_v2",
        contract_ids = ['0xba12222222228d8ba445958a75a0704d566bf2c8', '0xe96a45f66bdda121b24f0a861372a72e8889523d'])


def test_contract_state_params_require_protocol_system():
    with pytest.raises(ValidationError):
        ContractStateParams(contract_ids=["0xba12222222228d8ba445958a75a0704d566bf2c8"])


def test_protocol_state_params_require_protocol_system():
    with pytest.raises(ValidationError):
        ProtocolStateParams()
