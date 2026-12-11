#!/bin/sh

OLLAMA_BASE_MODEL=${OLLAMA_BASE_MODEL:-martain7r/finance-llama-8b}
OLLAMA_MODEL_NAME=${OLLAMA_MODEL_NAME:-fin-expert}
OLLAMA_READY_TIMEOUT=${OLLAMA_READY_TIMEOUT:-60}

sed -i "s|^FROM .*|FROM ${OLLAMA_BASE_MODEL}|" Modelfile

# pull/create talk to the server, so it has to be up first.
ollama serve &
SERVE_PID=$!

# `ollama list` succeeds only once the API answers; the image ships no curl.
i=0
until ollama list >/dev/null 2>&1; do
    if ! kill -0 "$SERVE_PID" 2>/dev/null; then
        echo "ERROR: ollama serve exited before becoming ready" >&2
        exit 1
    fi
    i=$((i + 1))
    if [ "$i" -ge "$OLLAMA_READY_TIMEOUT" ]; then
        echo "ERROR: ollama serve not ready after ${OLLAMA_READY_TIMEOUT}s" >&2
        exit 1
    fi
    sleep 1
done

# A failed create is not fatal for the container, but the bot silently falls
# back to rule-based decisions without the model, so make it loud.
if ! ollama pull "${OLLAMA_BASE_MODEL}"; then
    echo "ERROR: failed to pull base model ${OLLAMA_BASE_MODEL}" >&2
fi
if ! ollama create "${OLLAMA_MODEL_NAME}" -f Modelfile; then
    echo "ERROR: failed to create model ${OLLAMA_MODEL_NAME}; the bot will run rule-based only" >&2
fi

wait "$SERVE_PID"
