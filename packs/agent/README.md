# Local AI chat-edit agent adapter

This pack contains **no model weights** and performs **no network access**. It is
a line-JSON adapter that forwards a natural-language instruction to a local LLM
backend you supply through `PEEKABOO_AGENT_BACKEND`.

Install into the local pack store:

```bash
bash packs/agent/build.sh
```

Then point it at a local executable (for example an Ollama / llama.cpp wrapper
that turns an instruction into a structured edit plan):

```bash
export PEEKABOO_AGENT_BACKEND="/path/to/my-local-llm-wrapper"
```

The backend receives the viewer's request JSON line on stdin and must write one
JSON plan line on stdout (see `docs/AGENT-EDIT.md`). `PEEKABOO_AGENT_INSTRUCTION`
also carries the instruction text. Alternatively set `PEEKABOO_AGENT_BIN` to any
executable that speaks the viewer's line-JSON protocol directly, bypassing this
adapter.
