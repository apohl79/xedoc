"use strict";

window.XedocVoiceResponse = Object.freeze({
  async stream({ guiToken, transcript, signal, onAccepted, onText }) {
    const response = await fetch("/api/session/voice/turn/stream", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ guiToken, transcript }),
      signal,
    });
    if (!response.ok) {
      const result = await response.json().catch(() => ({}));
      throw new Error(result.error || "Xedoc voice turn failed.");
    }
    onAccepted();
    if (!response.body) throw new Error("Voice response streaming is unavailable.");
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    const encoder = new TextEncoder();
    let pending = "";
    let bytes = 0;
    let completed = false;
    try {
      while (!completed) {
        const { value, done } = await reader.read();
        pending += decoder.decode(value, { stream: !done });
        if (pending.length > 65_536) throw new Error("Voice response is too large.");
        let boundary;
        while ((boundary = pending.indexOf("\n")) !== -1) {
          const line = pending.slice(0, boundary);
          pending = pending.slice(boundary + 1);
          if (!line.trim()) continue;
          const event = JSON.parse(line);
          if (event.type === "error") throw new Error(event.error || "Xedoc voice turn failed.");
          if (event.type === "done") {
            completed = true;
            break;
          }
          if (event.type !== "delta" || typeof event.text !== "string") {
            throw new Error("Xedoc sent an invalid voice response.");
          }
          bytes += encoder.encode(event.text).length;
          if (bytes > 16_384) throw new Error("Voice response is too large.");
          onText(event.text);
        }
        if (done && !completed) throw new Error("Xedoc voice response was interrupted.");
      }
    } finally {
      await reader.cancel().catch(() => {});
      reader.releaseLock();
    }
  },

  speechQueue({ active, split, synthesize, play }) {
    let pending = "";
    let running = null;
    let playback = Promise.resolve();
    let failure = null;
    function start() {
      if (running || failure || !active() || !pending.trim()) return;
      running = (async () => {
        while (pending.trim() && active()) {
          const text = pending;
          pending = "";
          for (const chunk of split(text)) {
            if (!active()) return;
            const audio = await synthesize(chunk);
            await playback;
            if (!active()) return;
            playback = play(audio);
            // Keep errors handled while the next chunk is being synthesized.
            void playback.catch((error) => { failure = error; });
          }
        }
      })().catch((error) => { failure = error; }).finally(() => {
        running = null;
        start();
      });
    }
    return {
      append(text) {
        if (failure) throw failure;
        pending += text;
        start();
      },
      async finish() {
        while (running) await running;
        await playback;
        if (failure) throw failure;
      },
    };
  },
});
