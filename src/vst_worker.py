"""Offline VST host worker. The parent owns all destination files."""

import sys
import wave

import dawdreamer as daw
import numpy as np


def render(mode, plugin_path, input_path, output_path, duration):
    if mode == "effect":
        with wave.open(input_path, "rb") as source:
            if source.getsampwidth() != 2 or source.getnchannels() != 2:
                raise ValueError("Expected a stereo PCM16 WAV from the host application.")
            rate = source.getframerate()
            if rate != 44_100:
                raise ValueError("Expected a 44.1 kHz WAV.")
            frames = source.getnframes()
            if not 0 < frames <= 44_100 * 600:
                raise ValueError("VST rendering supports up to ten minutes per export.")
            data = np.frombuffer(source.readframes(frames), "<i2")
        samples = np.ascontiguousarray(data.reshape((-1, 2)).T, dtype=np.float32)
        samples /= 32768.0
        inputs = 2
    else:
        rate = 44_100
        frames = int(duration)
        if not 0 < frames <= rate * 600:
            raise ValueError("VST rendering supports up to ten minutes per export.")
        inputs = 0

    engine = daw.RenderEngine(rate, 512)
    plugin = engine.make_plugin_processor("vst", plugin_path)
    plugin.disable_nonmain_buses()
    if (plugin.get_num_input_channels(), plugin.get_num_output_channels()) != (inputs, 2):
        if not plugin.can_set_bus(inputs, 2) or not plugin.set_bus(inputs, 2):
            raise ValueError("Plug-in must support stereo output and the selected input mode.")
    if mode == "effect":
        playback = engine.make_playback_processor("source", samples)
        graph = [(playback, []), (plugin, ["source"])]
    else:
        if not plugin.load_midi(input_path):
            raise ValueError("The VST instrument could not load the MIDI file.")
        graph = [(plugin, [])]

    if not engine.load_graph(graph):
        raise RuntimeError("The plug-in graph could not be loaded.")
    latency = max(0, int(plugin.get_latency_samples()))
    if latency > rate * 10:
        raise ValueError("The plug-in reports more than ten seconds of latency.")
    # Round up to a sample boundary despite floating-point division in the host.
    if not engine.render((frames + latency + 0.5) / rate):
        raise RuntimeError("The plug-in did not complete its render.")
    audio = engine.get_audio()
    if audio.shape[0] != 2 or audio.shape[1] < latency + frames:
        raise ValueError("The plug-in returned an incomplete stereo render.")
    audio = audio[:, latency : latency + frames]
    np.nan_to_num(audio, copy=False)
    np.clip(audio, -1, 1, out=audio)
    pcm = np.rint(audio.T * 32767).astype("<i2")
    with wave.open(output_path, "wb") as output:
        output.setnchannels(2)
        output.setsampwidth(2)
        output.setframerate(rate)
        output.writeframes(pcm.tobytes())


if __name__ == "__main__":
    try:
        render(*sys.argv[1:])
    except Exception as error:
        print(f"VST render failed: {error}", file=sys.stderr)
        sys.exit(1)
