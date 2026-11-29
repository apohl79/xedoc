"use strict";

(() => {
  const button = document.getElementById("voice");
  const menu = document.getElementById("voice-menu");
  const providerButtons = {
    auto: document.getElementById("voice-provider-auto"),
    live: document.getElementById("voice-provider-live"),
    local: document.getElementById("voice-provider-local"),
  };
  const languageButtons = {
    auto: document.getElementById("voice-language-auto"),
    en: document.getElementById("voice-language-en"),
    de: document.getElementById("voice-language-de"),
  };
  const backendNote = document.getElementById("voice-backend-note");
  const status = document.getElementById("voice-status");
  const confidence = document.getElementById("voice-confidence");
  const segmentationTimeout = document.getElementById("voice-segmentation-timeout");
  const voiceSelection = document.getElementById("voice-selection");
  const sessionMatch = location.pathname.match(/^\/session-ui\/([^/]+)(?:\/|$)/);
  if (!button || !menu || Object.values(providerButtons).some((item) => !item)
      || Object.values(languageButtons).some((item) => !item)
      || !backendNote || !status || !confidence || !segmentationTimeout
      || !voiceSelection || !sessionMatch) return;

  const guiToken = sessionMatch[1];
  const AudioContext = window.AudioContext || window.webkitAudioContext;
  const targetSampleRate = 16_000;
  const silenceThreshold = 0.018;
  const maxRecordingDurationMs = 24_000;
  const maxSynthesisTextBytes = 1000;
  const encoder = new TextEncoder();
  let activeSession = null;
  let voiceCapabilities = {
    available: false,
    unavailableReason: "Voice availability could not be checked.",
    liveAvailable: false,
    liveUnavailableReason: "Voice availability could not be checked.",
  };
  let selectedProvider = "auto";
  let selectedLanguage = "auto";
  const selectedVoices = { local: "", live: "" };
  for (const provider of Object.keys(selectedVoices)) {
    try { selectedVoices[provider] = localStorage.getItem(`xedoc-voice-${provider}-voice`) || ""; } catch {}
  }
  voiceSelection.addEventListener("change", () => {
    const provider = resolvedProvider();
    selectedVoices[provider] = voiceSelection.value;
    try { localStorage.setItem(`xedoc-voice-${provider}-voice`, voiceSelection.value); } catch {}
  });
  try {
    const saved = Number(localStorage.getItem("xedoc-voice-segmentation-timeout"));
    if (saved >= 0.1 && saved <= 10) segmentationTimeout.value = String(saved);
  } catch {}
  segmentationTimeout.addEventListener("change", () => {
    segmentationTimeout.value = String(Math.max(0.1, Math.min(10,
      Math.round((Number(segmentationTimeout.value) || 1) * 10) / 10)));
    try { localStorage.setItem("xedoc-voice-segmentation-timeout", segmentationTimeout.value); } catch {}
  });
  try {
    const saved = localStorage.getItem("xedoc-voice-language");
    if (Object.hasOwn(languageButtons, saved)) selectedLanguage = saved;
  } catch {}
  try {
    const saved = localStorage.getItem("xedoc-voice-provider");
    if (Object.hasOwn(providerButtons, saved)) selectedProvider = saved;
  } catch {}
  try {
    const saved = Number(localStorage.getItem("xedoc-voice-confidence"));
    if (saved >= 1 && saved <= 100) confidence.value = String(saved);
  } catch {}
  confidence.addEventListener("change", () => {
    confidence.value = String(Math.max(1, Math.min(100, Math.round(Number(confidence.value) || 95))));
    try { localStorage.setItem("xedoc-voice-confidence", confidence.value); } catch {}
  });

  function confidenceThreshold() {
    const value = Number(confidence.value);
    return (value >= 1 && value <= 100 ? value : 95) / 100;
  }

  function segmentationTimeoutMs() {
    const value = Number(segmentationTimeout.value);
    return (value >= 0.1 && value <= 10 ? value : 1) * 1000;
  }

  button.hidden = false;
  button.disabled = false;

  function setStatus(message) {
    status.textContent = message;
  }

  function resolvedProvider() {
    return selectedProvider === "auto"
      ? voiceCapabilities.liveAvailable ? "live" : "local"
      : selectedProvider;
  }

  function providerAvailable(provider) {
    return provider === "live" ? voiceCapabilities.liveAvailable : voiceCapabilities.available;
  }

  function unavailableReason(provider) {
    return provider === "live"
      ? voiceCapabilities.liveUnavailableReason
      : voiceCapabilities.unavailableReason;
  }

  function updateProviderMenu() {
    for (const [language, languageButton] of Object.entries(languageButtons)) {
      languageButton.setAttribute("aria-checked", selectedLanguage === language ? "true" : "false");
      languageButton.disabled = Boolean(activeSession);
    }
    for (const [provider, providerButton] of Object.entries(providerButtons)) {
      providerButton.setAttribute("aria-checked", selectedProvider === provider ? "true" : "false");
      providerButton.disabled = Boolean(activeSession);
    }
    const automaticProvider = activeSession?.provider || resolvedProvider();
    const voices = (voiceCapabilities.voices || []).filter((voice) =>
      voice.provider === automaticProvider
      && (voice.provider !== "live" || voiceCapabilities.liveAvailable));
    voiceSelection.replaceChildren(new Option(!providerAvailable(automaticProvider)
      ? "No voices available" : automaticProvider === "live"
        ? "Default (Marin)" : "Automatic (speech language)", ""));
    for (const voice of voices) voiceSelection.add(new Option(voice.name, voice.id));
    voiceSelection.value = voices.some((voice) => voice.id === selectedVoices[automaticProvider])
      ? selectedVoices[automaticProvider] : "";
    selectedVoices[automaticProvider] = voiceSelection.value;
    voiceSelection.disabled = Boolean(activeSession) || !providerAvailable(automaticProvider);
    confidence.disabled = automaticProvider === "live";
    segmentationTimeout.disabled = automaticProvider === "live";
    if (selectedProvider === "auto") {
      setStatus(providerAvailable(automaticProvider)
        ? `Automatic is using ${automaticProvider === "live" ? "GPT-Live" : "local speech"}.`
        : `No voice provider is ready. ${unavailableReason(automaticProvider) || ""}`);
    } else if (providerAvailable(selectedProvider)) {
      setStatus(selectedProvider === "live"
        ? "GPT-Live uses its own turn detection and delegates each turn to Xedoc."
        : "Local speech uses host STT/TTS and Smart Turn; Xedoc handles reasoning.");
    } else {
      setStatus(unavailableReason(selectedProvider) || "This voice provider is unavailable.");
    }
    backendNote.textContent = voiceCapabilities.liveAvailable
      ? "GPT-Live uses the host API key; Local speech models run on the host."
      : `${voiceCapabilities.liveUnavailableReason || "GPT-Live is unavailable."} Local speech models run on the host.`;
  }

  function canStartVoice() {
    return providerAvailable(resolvedProvider());
  }

  function positionMenu(x, y, alignRight = false, above = false) {
    menu.hidden = false;
    const bounds = menu.getBoundingClientRect();
    const left = alignRight ? x - bounds.width : x;
    const top = above ? y - bounds.height : y;
    menu.style.left = `${Math.max(8, Math.min(left, innerWidth - bounds.width - 8))}px`;
    menu.style.top = `${Math.max(8, Math.min(top, innerHeight - bounds.height - 8))}px`;
    button.setAttribute("aria-expanded", "true");
  }

  function closeMenu() {
    menu.hidden = true;
    button.setAttribute("aria-expanded", "false");
  }

  function isActive(session) {
    return activeSession === session && !session.closed;
  }

  function canWork(session) {
    return isActive(session) && !session.closing;
  }

  function stopMicrophone(microphone) {
    for (const track of microphone?.getTracks() || []) track.stop();
  }

  function liveEventId(prefix) {
    const suffix = globalThis.crypto?.randomUUID
      ? globalThis.crypto.randomUUID()
      : `${Date.now()}-${Math.random().toString(16).slice(2)}`;
    return `${prefix}-${suffix}`;
  }

  function sendLiveEvent(session, type, fields = {}) {
    if (session.dataChannel?.readyState !== "open") {
      throw new Error("GPT-Live data channel is not connected.");
    }
    session.dataChannel.send(JSON.stringify({
      type,
      event_id: liveEventId("xedoc"),
      ...fields,
    }));
  }

  function releaseLiveConnection(session, stopStream = true) {
    if (session.dataChannel?.readyState !== "closed") session.dataChannel?.close();
    session.peerConnection?.close();
    if (session.remoteAudio) {
      session.remoteAudio.pause();
      session.remoteAudio.srcObject = null;
      session.remoteAudio.remove();
      session.remoteAudio = null;
    }
    if (stopStream) {
      stopMicrophone(session.microphone);
      session.microphone = null;
    }
  }

  function closeLiveConnection(session) {
    if (session.dataChannel?.readyState !== "open" || !session.liveStarted || session.liveClosed) {
      releaseLiveConnection(session);
      return;
    }
    try {
      sendLiveEvent(session, "session.close");
    } catch {}
    stopMicrophone(session.microphone);
    session.microphone = null;
    void Promise.race([
      session.liveClosedPromise,
      new Promise((resolve) => setTimeout(resolve, 1500)),
    ]).finally(() => releaseLiveConnection(session, false));
  }

  async function post(path, body, signal) {
    const response = await fetch(path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ guiToken, ...body }),
      signal,
    });
    const result = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(result.error || "Voice request failed");
    return result;
  }

  async function loadVoiceStatus() {
    setStatus("Checking voice availability…");
    try {
      voiceCapabilities = await post("/api/session/voice/mode", {});
    } catch {
      voiceCapabilities = {
        available: false,
        unavailableReason: "Voice availability could not be checked.",
        liveAvailable: false,
        liveUnavailableReason: "Voice availability could not be checked.",
      };
    }
    updateProviderMenu();
    button.title = canStartVoice() ? "Start voice conversation" : "Voice unavailable — show details";
    button.setAttribute("aria-label", button.title);
  }

  function downsampleToPcm16(samples, sourceRate) {
    const ratio = sourceRate / targetSampleRate;
    const output = new Int16Array(Math.floor(samples.length / ratio));
    for (let index = 0; index < output.length; index += 1) {
      const start = Math.floor(index * ratio);
      const end = Math.min(Math.floor((index + 1) * ratio), samples.length);
      let sum = 0;
      for (let sourceIndex = start; sourceIndex < end; sourceIndex += 1) {
        sum += samples[sourceIndex];
      }
      const value = sum / Math.max(1, end - start);
      output[index] = value < 0
        ? Math.round(Math.max(-1, value) * 32768)
        : Math.round(Math.min(1, value) * 32767);
    }
    return output;
  }

  function wavBase64(chunks) {
    const sampleCount = chunks.reduce((total, chunk) => total + chunk.length, 0);
    const bytes = new ArrayBuffer(44 + sampleCount * 2);
    const view = new DataView(bytes);
    const writeText = (offset, value) => {
      for (let index = 0; index < value.length; index += 1) {
        view.setUint8(offset + index, value.charCodeAt(index));
      }
    };
    writeText(0, "RIFF");
    view.setUint32(4, 36 + sampleCount * 2, true);
    writeText(8, "WAVE");
    writeText(12, "fmt ");
    view.setUint32(16, 16, true);
    view.setUint16(20, 1, true);
    view.setUint16(22, 1, true);
    view.setUint32(24, targetSampleRate, true);
    view.setUint32(28, targetSampleRate * 2, true);
    view.setUint16(32, 2, true);
    view.setUint16(34, 16, true);
    writeText(36, "data");
    view.setUint32(40, sampleCount * 2, true);
    let destination = 44;
    for (const chunk of chunks) {
      for (const sample of chunk) {
        view.setInt16(destination, sample, true);
        destination += 2;
      }
    }
    const binary = new Uint8Array(bytes);
    let encoded = "";
    const blockSize = 0x8000;
    for (let offset = 0; offset < binary.length; offset += blockSize) {
      encoded += String.fromCharCode(...binary.subarray(offset, offset + blockSize));
    }
    return btoa(encoded);
  }

  function decodeBase64(value) {
    const binary = atob(value);
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) {
      bytes[index] = binary.charCodeAt(index);
    }
    return bytes.buffer;
  }

  function splitSynthesisText(text) {
    const chunks = [];
    let current = "";
    for (const character of Array.from(text)) {
      if (encoder.encode(current + character).length > maxSynthesisTextBytes && current) {
        const boundary = current.lastIndexOf(" ");
        if (boundary > 0) {
          chunks.push(current.slice(0, boundary + 1));
          current = current.slice(boundary + 1);
        } else {
          chunks.push(current);
          current = "";
        }
      }
      current += character;
    }
    if (current.trim()) chunks.push(current);
    return chunks;
  }

  function stopCapture(session) {
    if (session.processor) {
      session.processor.onaudioprocess = null;
      session.processor.disconnect();
      session.processor = null;
    }
    session.source?.disconnect();
    session.source = null;
    session.silentGain?.disconnect();
    session.silentGain = null;
    stopMicrophone(session.microphone);
    session.microphone = null;
  }

  function finishVoice(session, message = "Voice conversation stopped") {
    if (session.closed) return;
    session.closed = true;
    session.responseAbort?.abort();
    session.closing = false;
    if (session.provider === "live") closeLiveConnection(session);
    else stopCapture(session);
    try {
      session.playback?.stop();
    } catch {
      // Playback may already have ended.
    }
    session.playback = null;
    if (session.audioContext && session.audioContext.state !== "closed") {
      void session.audioContext.close();
    }
    if (activeSession !== session) return;
    activeSession = null;
    button.disabled = false;
    button.setAttribute("aria-pressed", "false");
    button.title = canStartVoice() ? "Start voice conversation" : "Voice unavailable — show details";
    button.setAttribute("aria-label", button.title);
    updateProviderMenu();
    setStatus(message);
  }

  function stopVoice(session, message = "Voice conversation stopped") {
    if (!isActive(session)) return;
    session.closing = true;
    finishVoice(session, message);
  }

  async function playAudio(session, audioBase64) {
    if (!canWork(session)) return;
    const buffer = await session.audioContext.decodeAudioData(decodeBase64(audioBase64));
    if (!canWork(session)) return;
    const source = session.audioContext.createBufferSource();
    session.playback = source;
    source.buffer = buffer;
    source.connect(session.audioContext.destination);
    await new Promise((resolve) => {
      source.addEventListener("ended", resolve, { once: true });
      source.start();
    });
    source.disconnect();
    if (session.playback === source) session.playback = null;
  }

  function responseSpeech(session) {
    const locale = session.language === "auto"
      ? session.detectedLanguage || (navigator.language?.toLowerCase().startsWith("de") ? "de" : "en")
      : session.language;
    return window.XedocVoiceResponse.speechQueue({
      active: () => canWork(session),
      split: splitSynthesisText,
      synthesize: async (text) => {
        const result = await post("/api/session/voice/synthesize",
          { text, locale, voice: session.voice || null }, session.responseAbort.signal);
        return result.audioBase64;
      },
      play: (audio) => playAudio(session, audio),
    });
  }

  function updateTranscript(session, text) {
    if (!text.trim()) return true;
    const prefix = session.draftBase;
    const draft = `${prefix}${prefix && !/\s$/.test(prefix) ? " " : ""}${text.trim()}`;
    if (!window.XedocVoiceComposer.replace(session.draftText, draft, session.threadId)) {
      finishVoice(session, "Voice stopped because the composer changed. Your draft was kept.");
      return false;
    }
    session.draftText = draft;
    return true;
  }

  async function transcribeSnapshot(session, audioBase64) {
    const result = await post("/api/session/voice/transcribe", {
      audioBase64, locale: session.language,
    });
    if (canWork(session)) {
      session.detectedLanguage = ["en", "de"].includes(result.language) ? result.language : null;
      updateTranscript(session, result.text || "");
    }
    return result.text || "";
  }

  function analyzeAudio(session) {
    if (!session.transcriptionInFlight
        && session.recordingMs - session.lastTranscriptionMs >= 1000) {
      session.lastTranscriptionMs = session.recordingMs;
      session.transcriptionInFlight = transcribeSnapshot(session, wavBase64(session.samples))
        .catch((error) => { if (canWork(session)) setStatus(error.message); })
        .finally(() => { session.transcriptionInFlight = null; });
    }
    if (!session.eouInFlight && session.recordingMs - session.lastEouMs >= 500) {
      const capturedMs = session.recordingMs;
      const utterance = session.utterance;
      session.lastEouMs = capturedMs;
      session.eouInFlight = post("/api/session/voice/endOfUtterance", {
        audioBase64: wavBase64(session.samples),
        confidenceThreshold: confidenceThreshold(),
      }).then((result) => {
        if (canWork(session) && !session.busy && session.utterance === utterance
            && result.probability >= confidenceThreshold()
            && session.silenceMs >= segmentationTimeoutMs() && session.lastSpeechMs <= capturedMs) {
          void processUtterance(session);
        }
      }).catch((error) => {
        if (canWork(session) && session.utterance === utterance) {
          finishVoice(session, `Turn detection failed: ${error.message}`);
        }
      }).finally(() => { session.eouInFlight = null; });
    }
  }

  async function processUtterance(session, action = "send") {
    const samples = session.samples;
    session.busy = true;
    stopCapture(session);
    let submittedText = null;
    try {
      if (!samples.length) return;
      setStatus("Transcribing locally on the host…");
      await session.transcriptionInFlight;
      if (!canWork(session)) return;
      const text = await transcribeSnapshot(session, wavBase64(samples));
      if (!canWork(session)) return;
      if (action === "draft") {
        finishVoice(session, "Recording limit reached. Your transcript is in the composer.");
        return;
      }
      if (!text.trim()) {
        throw new Error("No speech was recognized. Try again.");
      }
      submittedText = session.draftText;
      if (!window.XedocVoiceComposer.replace(submittedText, "", session.threadId)) {
        finishVoice(session, "Voice stopped because the composer changed. Your draft was kept.");
        return;
      }
      setStatus("Xedoc is responding…");
      session.responseAbort = new AbortController();
      const speech = responseSpeech(session);
      await window.XedocVoiceResponse.stream({
        guiToken, transcript: submittedText, signal: session.responseAbort.signal,
        onAccepted: () => { submittedText = null; },
        onText: (text) => {
          if (!canWork(session)) return;
          setStatus("Speaking Xedoc’s response…");
          speech.append(text);
        },
      });
      await speech.finish();
      if (canWork(session)) setStatus("Listening…");
    } catch (error) {
      if (!canWork(session)) return;
      if (submittedText) window.XedocVoiceComposer.replace("", submittedText, session.threadId);
      finishVoice(session, error instanceof Error ? error.message : "Voice request failed.");
    } finally {
      session.samples = [];
      session.preRoll = [];
      session.preRollMs = 0;
      session.speechStarted = false;
      session.silenceMs = 0;
      session.recordingMs = 0;
      session.lastSpeechMs = 0;
      session.lastTranscriptionMs = 0;
      session.lastEouMs = 0;
      session.busy = false;
      if (canWork(session)) void startCapture(session);
    }
  }

  function handleAudioFrame(session, samples) {
    if (!canWork(session) || session.busy || !session.processor) return;
    let energy = 0;
    for (const sample of samples) energy += sample * sample;
    const loudness = Math.sqrt(energy / samples.length);
    const durationMs = (samples.length / session.audioContext.sampleRate) * 1000;
    const pcm = downsampleToPcm16(samples, session.audioContext.sampleRate);

    if (!session.speechStarted) {
      session.preRoll.push(pcm);
      session.preRollMs += durationMs;
      while (session.preRollMs > 250 && session.preRoll.length > 1) {
        const removed = session.preRoll.shift();
        session.preRollMs -= (removed.length / targetSampleRate) * 1000;
      }
      if (loudness < silenceThreshold) return;
      const draft = window.XedocVoiceComposer.read();
      if (!draft) {
        finishVoice(session, "Voice stopped because the composer is unavailable.");
        return;
      }
      session.draftBase = draft.text;
      session.draftText = draft.text;
      session.threadId = draft.threadId;
      session.utterance += 1;
      session.speechStarted = true;
      session.samples = session.preRoll;
      session.recordingMs = session.preRollMs;
      session.preRoll = [];
      session.preRollMs = 0;
    } else {
      session.samples.push(pcm);
    }
    session.recordingMs += durationMs;

    if (loudness >= silenceThreshold) {
      session.silenceMs = 0;
      session.lastSpeechMs = session.recordingMs;
    } else {
      session.silenceMs += durationMs;
    }

    if (session.recordingMs >= maxRecordingDurationMs) void processUtterance(session, "draft");
    else analyzeAudio(session);
  }

  async function startCapture(session, initialStream = null) {
    if (!canWork(session) || session.busy || session.captureStarting || session.microphone) {
      stopMicrophone(initialStream);
      return;
    }
    session.captureStarting = true;
    try {
      const microphone = initialStream || await navigator.mediaDevices.getUserMedia({
        audio: {
          channelCount: 1,
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
        },
      });
      if (!canWork(session)) {
        for (const track of microphone.getTracks()) track.stop();
        return;
      }
      session.microphone = microphone;
      session.source = session.audioContext.createMediaStreamSource(microphone);
      session.processor = session.audioContext.createScriptProcessor(4096, 1, 1);
      session.silentGain = session.audioContext.createGain();
      session.silentGain.gain.value = 0;
      session.processor.onaudioprocess = (event) => {
        handleAudioFrame(session, event.inputBuffer.getChannelData(0));
      };
      session.source.connect(session.processor);
      session.processor.connect(session.silentGain);
      session.silentGain.connect(session.audioContext.destination);
      setStatus("Listening…");
      button.disabled = false;
    } catch {
      if (canWork(session)) finishVoice(session, "Allow microphone access to use voice.");
    } finally {
      session.captureStarting = false;
    }
  }

  function waitForIceGathering(peerConnection) {
    if (peerConnection.iceGatheringState === "complete") return Promise.resolve();
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        peerConnection.removeEventListener("icegatheringstatechange", checkState);
        reject(new Error("Timed out gathering WebRTC connection details."));
      }, 12_000);
      const checkState = () => {
        if (peerConnection.signalingState === "closed") {
          clearTimeout(timer);
          peerConnection.removeEventListener("icegatheringstatechange", checkState);
          reject(new Error("GPT-Live connection was closed."));
          return;
        }
        if (peerConnection.iceGatheringState === "complete") {
          clearTimeout(timer);
          peerConnection.removeEventListener("icegatheringstatechange", checkState);
          resolve();
        }
      };
      peerConnection.addEventListener("icegatheringstatechange", checkState);
    });
  }

  function waitForLiveStarted(session) {
    let timer;
    return Promise.race([
      session.liveStartedPromise,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error("GPT-Live did not start in time.")), 15_000);
      }),
    ]).finally(() => clearTimeout(timer));
  }

  function splitLiveText(text) {
    const characters = Array.from(text);
    const chunks = [];
    let chunk = "";
    let chunkBytes = 0;
    for (const character of characters) {
      const characterBytes = encoder.encode(character).length;
      if (chunkBytes + characterBytes > 400 && chunk) {
        chunks.push(chunk);
        chunk = "";
        chunkBytes = 0;
      }
      chunk += character;
      chunkBytes += characterBytes;
    }
    if (chunk) chunks.push(chunk);
    return chunks;
  }

  function updateLiveTranscript(session, delta) {
    if (typeof delta !== "string" || !delta) return;
    if (!session.liveDraftStarted) {
      const draft = window.XedocVoiceComposer.read();
      if (!draft || draft.threadId !== session.threadId) {
        finishVoice(session, "Voice stopped because the composer is unavailable.");
        return;
      }
      session.draftBase = draft.text;
      session.draftText = draft.text;
      session.liveDraftStarted = true;
    }
    session.liveTranscript += delta;
    const prefix = session.draftBase;
    const text = `${prefix}${prefix && !/\s$/.test(prefix) ? " " : ""}${session.liveTranscript}`;
    if (!window.XedocVoiceComposer.replace(session.draftText, text, session.threadId)) {
      finishVoice(session, "Voice stopped because the composer changed. Your draft was kept.");
      return;
    }
    session.draftText = text;
  }

  async function processLiveDelegations(session) {
    if (session.processingDelegations) return;
    session.processingDelegations = true;
    while (session.liveDelegations.length && canWork(session)) {
      const delegation = session.liveDelegations.shift();
      let pendingText = "";
      try {
        setStatus("Xedoc is responding…");
        session.responseAbort = new AbortController();
        await window.XedocVoiceResponse.stream({
          guiToken, transcript: delegation.transcript, signal: session.responseAbort.signal,
          onAccepted: () => { delegation.accepted = true; },
          onText: (text) => {
            if (!canWork(session)) return;
            pendingText += text;
            if (!pendingText.trim()) return;
            for (const chunk of splitLiveText(pendingText)) {
              sendLiveEvent(session, "session.commentary.append", {
                delegation_id: delegation.id, content: chunk,
              });
            }
            pendingText = "";
          },
        });
        setStatus("Listening with GPT-Live…");
      } catch (error) {
        if (!canWork(session)) return;
        const currentDraft = window.XedocVoiceComposer.read();
        if (!delegation.accepted && currentDraft?.threadId === session.threadId && !currentDraft.text
            && !session.liveTranscript) {
          window.XedocVoiceComposer.replace("", delegation.transcript, session.threadId);
        }
        try {
          sendLiveEvent(session, "session.commentary.append", {
            delegation_id: delegation.id,
            content: "I couldn't get a response from Xedoc. Please try again.",
          });
        } catch {}
        setStatus(error instanceof Error ? error.message : "The Xedoc voice turn failed.");
      }
    }
    session.processingDelegations = false;
  }

  function handleLiveEvent(session, event) {
    if (event.type !== "session.closed" && !canWork(session)) return;
    if (event.type === "session.started") {
      session.liveStarted = true;
      session.resolveLiveStarted?.();
      if (canWork(session)) setStatus("Listening with GPT-Live…");
    } else if (event.type === "session.input_transcript.delta") {
      updateLiveTranscript(session, event.delta);
    } else if (event.type === "session.delegation.created") {
      if (event.delegation?.target !== "client" || typeof event.delegation.id !== "string") return;
      const transcript = session.draftText?.trim();
      if (!transcript) {
        setStatus("GPT-Live requested Xedoc without a transcript.");
        return;
      }
      try {
        sendLiveEvent(session, "session.thinking.append", {
          delegation_id: event.delegation.id,
          content: "",
        });
      } catch {}
      if (!window.XedocVoiceComposer.replace(session.draftText, "", session.threadId)) {
        finishVoice(session, "Voice stopped because the composer changed. Your draft was kept.");
        return;
      }
      session.liveDelegations.push({ id: event.delegation.id, transcript });
      session.liveTranscript = "";
      session.liveDraftStarted = false;
      session.draftBase = "";
      session.draftText = "";
      void processLiveDelegations(session);
    } else if (event.type === "error") {
      const message = event.error?.message || "GPT-Live reported an error.";
      session.rejectLiveStarted?.(new Error(message));
      if (canWork(session) && session.liveStarted) finishVoice(session, message);
    } else if (event.type === "session.closed") {
      session.liveClosed = true;
      session.resolveLiveClosed?.();
      if (canWork(session)) finishVoice(session, "GPT-Live session closed.");
    }
  }

  async function startLiveVoice(allowFallback) {
    if (typeof RTCPeerConnection !== "function") {
      if (allowFallback && voiceCapabilities.available) {
        await startLocalVoice();
        return;
      }
      setStatus("WebRTC is unavailable in this browser.");
      return;
    }
    const draft = window.XedocVoiceComposer.read();
    if (!draft) {
      setStatus("Connect to the session before starting voice.");
      return;
    }
    const session = {
      provider: "live",
      microphone: null,
      peerConnection: null,
      dataChannel: null,
      remoteAudio: null,
      threadId: draft.threadId,
      draftBase: "",
      draftText: "",
      liveTranscript: "",
      liveDraftStarted: false,
      liveDelegations: [],
      processingDelegations: false,
      liveStarted: false,
      liveClosed: false,
      liveStartedPromise: null,
      resolveLiveStarted: null,
      rejectLiveStarted: null,
      liveClosedPromise: null,
      resolveLiveClosed: null,
      closed: false,
      closing: false,
    };
    session.liveStartedPromise = new Promise((resolve, reject) => {
      session.resolveLiveStarted = resolve;
      session.rejectLiveStarted = reject;
    });
    session.liveStartedPromise.catch(() => {});
    session.liveClosedPromise = new Promise((resolve) => {
      session.resolveLiveClosed = resolve;
    });
    activeSession = session;
    button.disabled = true;
    button.setAttribute("aria-pressed", "true");
    button.setAttribute("aria-label", "Stop voice conversation");
    button.title = "Stop voice conversation";
    updateProviderMenu();
    setStatus("Connecting to GPT-Live…");
    try {
      session.microphone = await navigator.mediaDevices.getUserMedia({
        audio: {
          channelCount: 1,
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
        },
      });
      if (!canWork(session)) {
        releaseLiveConnection(session);
        return;
      }
      session.peerConnection = new RTCPeerConnection();
      session.remoteAudio = document.createElement("audio");
      session.remoteAudio.autoplay = true;
      session.remoteAudio.playsInline = true;
      session.remoteAudio.setAttribute("aria-hidden", "true");
      session.remoteAudio.style.display = "none";
      document.body.append(session.remoteAudio);
      session.peerConnection.ontrack = (event) => {
        session.remoteAudio.srcObject = event.streams[0];
        void session.remoteAudio.play().catch(() => {});
      };
      for (const track of session.microphone.getTracks()) {
        session.peerConnection.addTrack(track, session.microphone);
      }
      session.dataChannel = session.peerConnection.createDataChannel("oai-events");
      session.dataChannel.onmessage = (event) => {
        try {
          handleLiveEvent(session, JSON.parse(event.data));
        } catch {
          if (canWork(session)) finishVoice(session, "GPT-Live sent an invalid event.");
        }
      };
      session.dataChannel.onclose = () => {
        session.resolveLiveClosed?.();
        if (!session.liveStarted) {
          session.rejectLiveStarted?.(new Error("GPT-Live data channel closed before starting."));
        } else if (canWork(session)) {
          finishVoice(session, "GPT-Live connection closed.");
        }
      };
      session.dataChannel.onerror = () => {
        const error = new Error("GPT-Live data channel failed.");
        session.rejectLiveStarted?.(error);
        if (canWork(session) && session.liveStarted) finishVoice(session, error.message);
      };
      session.peerConnection.onconnectionstatechange = () => {
        if (session.peerConnection.connectionState === "failed") {
          session.rejectLiveStarted?.(new Error("GPT-Live WebRTC connection failed."));
          if (canWork(session) && session.liveStarted) {
            finishVoice(session, "GPT-Live WebRTC connection failed.");
          }
        }
      };
      const offer = await session.peerConnection.createOffer();
      await session.peerConnection.setLocalDescription(offer);
      await waitForIceGathering(session.peerConnection);
      if (!canWork(session)) {
        releaseLiveConnection(session);
        return;
      }
      if (!session.peerConnection.localDescription?.sdp) {
        throw new Error("WebRTC did not produce an SDP offer.");
      }
      const answer = await post("/api/session/voice/liveSession", {
        sdp: session.peerConnection.localDescription.sdp,
        voice: selectedVoices.live || null,
      });
      if (!canWork(session)) {
        releaseLiveConnection(session);
        return;
      }
      await session.peerConnection.setRemoteDescription({
        type: "answer",
        sdp: answer.sdp,
      });
      if (!canWork(session)) {
        releaseLiveConnection(session);
        return;
      }
      await waitForLiveStarted(session);
      if (canWork(session)) {
        button.disabled = false;
        setStatus("Listening with GPT-Live…");
      } else {
        closeLiveConnection(session);
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : "GPT-Live connection failed.";
      const microphone = session.microphone;
      const shouldFallback = allowFallback && voiceCapabilities.available && microphone;
      if (isActive(session) && shouldFallback) {
        session.closed = true;
        session.closing = true;
        releaseLiveConnection(session, false);
        activeSession = null;
        button.disabled = false;
        button.setAttribute("aria-pressed", "false");
        setStatus(`GPT-Live unavailable; switching to local speech. ${message}`);
        await startLocalVoice(microphone);
      } else if (isActive(session)) {
        finishVoice(session, `GPT-Live failed: ${message}`);
      } else {
        releaseLiveConnection(session);
      }
    }
  }

  async function startLocalVoice(initialStream = null) {
    if (!window.XedocVoiceComposer?.read()) {
      stopMicrophone(initialStream);
      setStatus("Connect to the session before starting voice.");
      return;
    }
    if (!AudioContext || !navigator.mediaDevices?.getUserMedia) {
      stopMicrophone(initialStream);
      setStatus("Audio capture is unavailable in this browser.");
      return;
    }
    const session = {
      provider: "local",
      voice: selectedVoices.local,
      language: selectedLanguage,
      detectedLanguage: null,
      audioContext: null,
      microphone: null,
      source: null,
      processor: null,
      silentGain: null,
      playback: null,
      samples: [],
      preRoll: [],
      preRollMs: 0,
      recordingMs: 0,
      silenceMs: 0,
      lastSpeechMs: 0,
      lastTranscriptionMs: 0,
      lastEouMs: 0,
      transcriptionInFlight: null,
      eouInFlight: null,
      utterance: 0,
      speechStarted: false,
      busy: false,
      captureStarting: false,
      closed: false,
      closing: false,
    };
    activeSession = session;
    button.disabled = true;
    button.setAttribute("aria-pressed", "true");
    button.setAttribute("aria-label", "Stop voice conversation");
    button.title = "Stop voice conversation";
    updateProviderMenu();
    setStatus("Requesting microphone…");
    let microphoneRequest = initialStream
      ? Promise.resolve(initialStream)
      : null;
    try {
      microphoneRequest ||= navigator.mediaDevices.getUserMedia({
        audio: {
          channelCount: 1,
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
        },
      });
      session.audioContext = new AudioContext();
      await Promise.all([microphoneRequest, session.audioContext.resume()]);
      const microphone = await microphoneRequest;
      await startCapture(session, microphone);
    } catch {
      if (microphoneRequest) {
        void microphoneRequest.then(stopMicrophone, () => {});
      }
      if (isActive(session)) finishVoice(session, "Allow microphone access to use voice.");
    }
  }

  async function startVoice() {
    if (!window.XedocVoiceComposer?.read()) {
      setStatus("Connect to the session before starting voice.");
      return;
    }
    const provider = resolvedProvider();
    if (!providerAvailable(provider)) {
      updateProviderMenu();
      const bounds = button.getBoundingClientRect();
      positionMenu(bounds.right, bounds.top - 8, true, true);
      return;
    }
    if (provider === "live") await startLiveVoice(selectedProvider === "auto");
    else await startLocalVoice();
  }

  button.addEventListener("click", () => {
    if (activeSession) stopVoice(activeSession);
    else if (canStartVoice()) {
      closeMenu();
      void startVoice();
    } else if (menu.hidden) {
      const bounds = button.getBoundingClientRect();
      positionMenu(bounds.right, bounds.top - 8, true, true);
    } else {
      closeMenu();
    }
  });
  button.addEventListener("contextmenu", (event) => {
    event.preventDefault();
    positionMenu(event.clientX, event.clientY);
  });
  for (const [provider, providerButton] of Object.entries(providerButtons)) {
    providerButton.addEventListener("click", () => {
      if (activeSession) return;
      selectedProvider = provider;
      try { localStorage.setItem("xedoc-voice-provider", provider); } catch {}
      updateProviderMenu();
      button.title = canStartVoice() ? "Start voice conversation" : "Voice unavailable — show details";
      button.setAttribute("aria-label", button.title);
      closeMenu();
    });
  }
  for (const [language, languageButton] of Object.entries(languageButtons)) {
    languageButton.addEventListener("click", () => {
      if (activeSession) return;
      selectedLanguage = language;
      try { localStorage.setItem("xedoc-voice-language", language); } catch {}
      updateProviderMenu();
      closeMenu();
    });
  }
  document.addEventListener("pointerdown", (event) => {
    if (!menu.hidden && !menu.contains(event.target) && event.target !== button) closeMenu();
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") closeMenu();
  });
  window.addEventListener("xedoc-composer-submit", () => {
    if (activeSession) stopVoice(activeSession);
  });
  window.addEventListener("message", (event) => {
    if (event.source !== window.parent || event.origin !== location.origin
        || event.data?.type !== "xedoc-session-hidden") return;
    if (activeSession) stopVoice(activeSession, "Voice stopped when this session was hidden.");
  });
  window.addEventListener("pagehide", () => {
    if (activeSession) finishVoice(activeSession, "");
  });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "hidden" && activeSession) stopVoice(activeSession);
  });
  void loadVoiceStatus();
})();
