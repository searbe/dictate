"""The local language model: a llama-server started on demand, and asking it things. It's dictate-core that
starts it and asks (core/src/llm.rs); this is how the rest of Dictate asks dictate-core.

server.warm() (at hotkey-down) picks the GPU (Vulkan: the larger model) if the card is idle with enough free
VRAM, else the CPU (the smaller model), so the model is loading while you speak. It's stopped after IDLE seconds
unused, so it doesn't hold the graphics card while you game. It only listens on 127.0.0.1.
"""

import logging

from . import ROOT, core

log = logging.getLogger(__name__)

SERVER = ROOT / "bin/llama/llama-server"
MODELS = {"gpu": ROOT / "models/qwen3.5-9b-q4_k_m.gguf", "cpu": ROOT / "models/qwen3.5-4b-q4_k_m.gguf"}
IDLE = 30  # seconds unused before unloading
CONTEXT = 8192  # tokens: the prompt and the answer together


def _setup():
    """Where the server and the models are, and how long things last: sent with every request (they're read
    when it's made, so a test or a benchmark can change them)."""
    return {"server": str(SERVER), "gpu_model": str(MODELS["gpu"]), "cpu_model": str(MODELS["cpu"]),
            "context": CONTEXT, "idle": IDLE}


def _ask(op, **head):
    return core.ask(op, setup=_setup(), **head)[0]


def gpu_ok() -> bool:
    """Whether the larger model would fit on the GPU now (an AMD card with enough VRAM free, and not busy)."""
    return _ask("llm", do="gpu_ok")["is"]


def gpu_present() -> bool:
    """Whether there's a GPU the larger model could use, when it's free (else it's always the CPU)."""
    return _ask("llm", do="gpu_present")["is"]


def _mode():
    """Where to load the model, if it isn't loaded."""
    return "gpu" if gpu_ok() else "cpu"


class Server:
    """The one llama-server everything shares: dictations (held from hotkey-down until pasted), and while
    transcribing, the topics and the summary (kept loaded for the whole call)."""

    @property
    def mode(self) -> str | None:
        """"gpu" or "cpu": where the loaded model runs (the larger one on the GPU), or None if none is loaded."""
        return _ask("llm", do="mode")["mode"]

    def warm(self, mode: str | None = None, hold: bool = True) -> None:
        """Start the server if it isn't running (without waiting for it to load); with hold, keep it loaded until
        release(). mode forces "gpu" or "cpu" (bench.py); by default it's decided from the GPU's current load."""
        core.send({"op": "llm", "do": "warm", "mode": mode or _mode(), "hold": hold, "setup": _setup()})

    def release(self) -> None:
        """The dictation that warmed it is done: it may be unloaded once it's been unused for IDLE seconds."""
        core.send({"op": "llm", "do": "release", "setup": _setup()})

    def keep(self, on: bool) -> None:
        """Keep the server loaded (while transcribing, for its topics), however long it's unused, until as many
        keep(False) as keep(True)."""
        core.send({"op": "llm", "do": "keep", "on": on, "setup": _setup()})

    def stop(self, if_idle: bool = False) -> None:
        _ask("llm", do="stop", if_idle=if_idle)

    def to_gpu(self) -> bool:
        """If the smaller model is loaded on the CPU (the GPU was busy), nothing is being refined, and the GPU is
        free now: load the larger one there instead. Returns whether it did. Slow: not on the GTK thread."""
        return gpu_ok() and _ask("llm", do="to_gpu")["did"]


server = Server()


# --- asking it ---
class Cut(ValueError):
    """The model's answer stopped at max_tokens, or at the end of the context: it isn't whole."""


def _answer(op, **head):
    """dictate-core's answer; OSError if the server couldn't be asked (as when it was asked from here)."""
    try:
        answer = _ask(op, mode=_mode(), **head)
    except core.Gone as err:
        raise OSError(str(err)) from err
    if "cut" in answer:
        raise Cut(answer["cut"])
    if "error" in answer:
        raise OSError(answer["error"])
    return answer


def tokens(text: str) -> int:
    """How many tokens text is, to the model loaded."""
    return _answer("tokens", text=text)["tokens"]


def fits(system: str, user: str, max_tokens: int) -> bool:
    """Whether a prompt leaves room in the context for an answer of max_tokens."""
    return _answer("fits", system=system, user=user, max_tokens=max_tokens)["fits"]


def chat(system: str, user: str, *, max_tokens: int, temperature: float = 0.0, schema: dict | None = None,
         timeout: float = 60, hold: bool = True) -> str:
    """The model's answer to user under system (as JSON matching schema, if given). Waits for it to load.
    hold: the caller is a dictation, which releases the server once it's pasted. Raises Cut if the answer was cut
    off (so half an answer is never taken for a whole one)."""
    return _answer("chat", system=system, user=user, max_tokens=max_tokens, temperature=temperature, schema=schema,
                   timeout=timeout, hold=hold)["text"]


def ask(system: str, user: str, schema: dict, max_tokens: int = 500) -> str:
    """The model's answer as JSON matching schema (the topics of a call)."""
    return chat(system, user, max_tokens=max_tokens, schema=schema, timeout=120, hold=False)


def write(system: str, user: str, max_tokens: int = 1500) -> str:
    """The model's answer as text (the live summary of a call)."""
    return chat(system, user, max_tokens=max_tokens, temperature=0.2, timeout=180, hold=False)
