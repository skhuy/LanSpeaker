package io.github.skhuy.lanspeaker;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.MediaRecorder;
import android.media.audiofx.AcousticEchoCanceler;
import android.os.Build;
import android.os.Process;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import okhttp3.WebSocket;
import okio.ByteString;

final class AudioStreams {
    static final class Speaker {
        private final ArrayBlockingQueue<ByteString> queue = new ArrayBlockingQueue<>(24);
        private final Thread thread = new Thread(this::play, "LanSpeaker playback");
        private final Consumer<String> onError;
        private volatile WireAudio.Mix mix = WireAudio.Mix.DEFAULT;
        private volatile int latencyMs = 50;
        private volatile boolean closed;

        Speaker(Consumer<String> onError) {
            this.onError = onError;
            thread.start();
        }

        void configure(WireAudio.Mix newMix, int newLatencyMs) {
            mix = newMix;
            latencyMs = Math.max(20, Math.min(150, newLatencyMs));
        }

        void enqueue(ByteString packet) {
            if (!closed && !queue.offer(packet)) {
                queue.poll();
                queue.offer(packet);
            }
        }

        void close() {
            closed = true;
            thread.interrupt();
        }

        private void play() {
            Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO);
            AudioTrack track = null;
            int rate = 0;
            int primed = 0;
            try {
                while (!closed) {
                    ByteString bytes = queue.poll(150, TimeUnit.MILLISECONDS);
                    if (bytes == null) {
                        if (track != null) {
                            track.pause();
                            track.flush();
                            primed = 0;
                        }
                        continue;
                    }
                    WireAudio.Packet packet = WireAudio.readSpeaker(bytes, mix);
                    if (packet == null) continue;
                    if (track == null || rate != packet.rate()) {
                        if (track != null) track.release();
                        track = null;
                        rate = packet.rate();
                        track = openSpeaker(rate, latencyMs);
                        primed = 0;
                    } else if ((packet.flags() & WireAudio.RESUME) != 0) {
                        track.pause();
                        track.flush();
                        primed = 0;
                    }

                    float[] samples = packet.stereo();
                    int offset = 0;
                    if (track.getPlayState() != AudioTrack.PLAYSTATE_PLAYING) {
                        // Prime without blocking. Some devices have smaller native buffers
                        // than the requested target latency, so start when either is reached.
                        offset = track.write(samples, 0, samples.length, AudioTrack.WRITE_NON_BLOCKING);
                        if (offset < 0) throw new IllegalStateException("AudioTrack prime: " + offset);
                        primed += offset / 2;
                        if (offset < samples.length || primed >= rate * latencyMs / 1000) track.play();
                    }
                    while (!closed && offset < samples.length) {
                        int written = track.write(samples, offset, samples.length - offset,
                                AudioTrack.WRITE_BLOCKING);
                        if (written <= 0) throw new IllegalStateException("AudioTrack write: " + written);
                        offset += written;
                    }
                }
            } catch (InterruptedException stopped) {
                Thread.currentThread().interrupt();
            } catch (RuntimeException failure) {
                if (!closed) onError.accept("手机扬声器无法播放：" + failure.getMessage());
            } finally {
                if (track != null) track.release();
            }
        }

        private static AudioTrack openSpeaker(int rate, int latencyMs) {
            int minimum = AudioTrack.getMinBufferSize(rate, AudioFormat.CHANNEL_OUT_STEREO,
                    AudioFormat.ENCODING_PCM_FLOAT);
            if (minimum <= 0) throw new IllegalStateException("不支持 " + rate + " Hz 浮点音频");
            int targetFrames = rate * latencyMs / 1000;
            int bufferBytes = Math.max(minimum, (targetFrames + rate / 50) * 8);
            AudioTrack track = new AudioTrack.Builder()
                    .setAudioAttributes(new AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build())
                    .setAudioFormat(new AudioFormat.Builder().setSampleRate(rate)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                            .setEncoding(AudioFormat.ENCODING_PCM_FLOAT).build())
                    .setBufferSizeInBytes(bufferBytes)
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .build();
            if (track.getState() != AudioTrack.STATE_INITIALIZED) {
                track.release();
                throw new IllegalStateException("AudioTrack 初始化失败");
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                track.setStartThresholdInFrames(Math.min(targetFrames, track.getBufferSizeInFrames()));
            }
            return track;
        }
    }

    static final class Microphone {
        private static final int RATE = 48_000;
        private static final int FRAMES = 480;
        private final Thread thread = new Thread(this::record, "LanSpeaker microphone");
        private final WebSocket socket;
        private final boolean echoCancellation;
        private final Runnable onRecording;
        private final Consumer<String> onError;
        private AudioRecord recorder;
        private volatile boolean closed;

        Microphone(WebSocket socket, boolean echoCancellation, Runnable onRecording,
                   Consumer<String> onError) {
            this.socket = socket;
            this.echoCancellation = echoCancellation;
            this.onRecording = onRecording;
            this.onError = onError;
            thread.start();
        }

        synchronized void close() {
            closed = true;
            if (recorder != null) {
                try {
                    recorder.stop();
                } catch (IllegalStateException stoppedBySystem) {
                    // The recording thread still releases the recorder.
                }
            }
        }

        private void record() {
            Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO);
            AudioRecord input = null;
            AcousticEchoCanceler echo = null;
            try {
                int minimum = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO,
                        AudioFormat.ENCODING_PCM_16BIT);
                if (minimum <= 0) throw new IllegalStateException("不支持 48 kHz 单声道录音");
                input = new AudioRecord.Builder()
                        .setAudioSource(echoCancellation ? MediaRecorder.AudioSource.VOICE_COMMUNICATION
                                : MediaRecorder.AudioSource.MIC)
                        .setAudioFormat(new AudioFormat.Builder().setSampleRate(RATE)
                                .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                        .setBufferSizeInBytes(Math.max(minimum, FRAMES * 8)).build();
                if (input.getState() != AudioRecord.STATE_INITIALIZED) {
                    throw new IllegalStateException("AudioRecord 初始化失败");
                }
                if (echoCancellation && AcousticEchoCanceler.isAvailable()) {
                    echo = AcousticEchoCanceler.create(input.getAudioSessionId());
                    if (echo != null) echo.setEnabled(true);
                }
                synchronized (this) {
                    if (closed) return;
                    input.startRecording();
                    if (input.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
                        throw new IllegalStateException("系统没有开始录音");
                    }
                    recorder = input;
                }
                socket.send("{\"type\":\"mic_state\",\"active\":true}");
                onRecording.run();

                short[] chunk = new short[FRAMES];
                int sequence = 0;
                while (!closed) {
                    int size = input.read(chunk, 0, chunk.length, AudioRecord.READ_BLOCKING);
                    if (closed) break;
                    if (size <= 0) throw new IllegalStateException("AudioRecord read: " + size);
                    // Prefer fresh speech when Wi-Fi falls behind.
                    if (socket.queueSize() < 32 * 1024
                            && !socket.send(WireAudio.writeMicrophone(sequence++, RATE, chunk, size))) break;
                }
            } catch (RuntimeException failure) {
                if (!closed) onError.accept("手机麦克风无法录音：" + failure.getMessage());
            } finally {
                synchronized (this) {
                    recorder = null;
                    if (echo != null) echo.release();
                    if (input != null) input.release();
                }
            }
        }
    }
}
