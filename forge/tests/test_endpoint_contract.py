"""Compare the Forge reader to the product checkout's endpoint examples."""

from pathlib import Path

import pytest

from sermo_forge.persona.endpoints import Endpoints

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
    assert profile.bind("model-a").protocol == wire
    assert config.roles.chat.model == "model-a"
    model = profile.models[0]
    assert model.id == "model-a" and model.vision is True and model.max_image_bytes == 90000


def test_product_example_including_the_optional_speech_role():
    readme = (REPO / "README.md").read_text(encoding="utf-8")
    example = readme.split("```toml\n", 1)[1].split("```", 1)[0]
    assert Endpoints.from_toml(example).roles.persona.model == "model-a"
    assert Endpoints.from_toml(example.replace("# tts =", "tts =")).roles.tts.model == "tts-1"
