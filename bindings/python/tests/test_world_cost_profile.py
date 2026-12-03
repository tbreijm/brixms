"""Public stdio transport for opt-in world commit diagnostics."""

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from brix import BrixClient  # noqa: E402


def test_cost_profile_covers_fresh_work_and_not_cached_receipts(brix_bin, tmp_path):
    source = tmp_path / "music.brix"
    source.write_text(
        "rel input songs: { id: Str } key id\n"
        "rel derived heard = select { id: s.id } from s in songs\n"
    )
    batch = {
        "schema": "brix.world.batch@1", "expected_base_revision": 0,
        "idempotency_key": "seed",
        "operations": [{"op": "upsert", "relation": "music::songs", "key": "a", "tuple": {"id": "a"}}],
    }
    with BrixClient(brix_bin=brix_bin) as client:
        world = tmp_path / "world"
        assert client.world_init(world, source)["ok"]
        result = client.world_batch(world, batch, profile=True)
        assert result["ok"]
        assert result["cost_profile"]["schema"] == "brix.world.cost-profile@1"
        assert any(row["relation"] == "music::heard" for row in result["cost_profile"]["relations"])
        replay = client.world_batch(world, batch, profile=True)
        assert replay["is_idempotent_replay"]
        assert replay["cost_profile"] is None
        assert replay["digest"] == result["digest"]
        assert "cost_profile" not in client.world_batch(world, batch)
        with pytest.raises(TypeError, match="boolean"):
            client.world_batch(world, batch, profile="yes")
