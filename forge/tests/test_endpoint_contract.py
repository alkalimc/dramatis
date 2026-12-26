"""Compare the Forge reader to the product checkout's endpoint examples."""

from pathlib import Path

import pytest

from sermo_forge.persona.endpoints import Endpoints, EndpointsError

REPO = Path(__file__).resolve().parents[2]


@pytest.mark.parametrize(("name", "wire"), [
    ("chat", "chat"), ("/v1/chat/completions", "chat"),
    ("responses", "responses"), ("/v1/responses", "responses"),
    ("messages", "messages"), ("anthropic", "messages"),
])
def test_engine_profile_works_with_every_interface_name(name, wire):
    text = (REPO / "engine/crates/api/tests/endpoints.toml").read_text(encoding="utf-8")
    config = Endpoints.from_toml(text.replace('"responses"', f'"{name}"'))
    profile = config.profile("primary")
    assert profile.wire_api == wire
    assert profile.bind("model-a").model == "model-a"
    assert config.roles.chat.model == "model-a"
    model = profile.models[0]
    assert model.id == "model-a" and model.vision is True and model.max_image_bytes == 90000


def test_product_example_including_the_optional_speech_role():
    readme = (REPO / "README.md").read_text(encoding="utf-8")
    example = readme.split("```toml\n", 1)[1].split("```", 1)[0]
    assert Endpoints.from_toml(example).roles.persona.model == "model-a"
    assert Endpoints.from_toml(example.replace("# tts =", "tts =")).roles.tts.model == "tts-1"


@pytest.mark.parametrize("line", [
    "price_in = nan", "price_in = 0.0", "price_in_cached = -1.0", "price_out = inf",
    "price_in_cache_write = -inf", "price_in = 1e-300\nprice_out = 1e300",
])
def test_invalid_prices_are_rejected_by_both_readers(line):
    text = (REPO / "engine/crates/api/tests/endpoints.toml").read_text(encoding="utf-8")
    with pytest.raises(EndpointsError, match="price"):
        Endpoints.from_toml(text.replace("vision = true", line))
