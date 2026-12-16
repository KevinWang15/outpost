package dev.outpost.android;

import android.Manifest;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Bundle;
import android.speech.RecognitionListener;
import android.speech.RecognizerIntent;
import android.speech.SpeechRecognizer;
import java.util.Locale;

/** Main-thread adapter for the device recognizer. Each callback belongs to
 * one attempt, including callbacks queued before cancel() or destroy(). */
final class Dictation {
    static final int REQUEST = 0x4f51;
    private static final String PERMISSION = "Allow microphone access for Outpost in Settings to dictate.";
    private static final String UNAVAILABLE = "On-device dictation is unavailable on this phone.";
    private static native void event(long id, String event, String text);

    private final OutpostActivity activity;
    private Attempt current;

    Dictation(OutpostActivity activity) {
        this.activity = activity;
    }

    void command(long id, String command, String language) {
        if (command.equals("start")) {
            cancel();
            if (activity.isDestroyed() || activity.isFinishing()) {
                event(id, "cancelled", null);
                return;
            }
            current = new Attempt(id, language);
            current.start();
        } else if (current != null && current.id == id) {
            if (command.equals("finish")) current.finish();
            else cancel();
        }
    }

    void permissionResult() {
        if (current == null || current.recognizer != null) return;
        if (hasPermission()) current.start();
        else current.end("error", PERMISSION);
    }

    private boolean hasPermission() {
        return activity.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED;
    }

    void cancel() {
        if (current != null) current.end("cancelled", null);
    }

    private final class Attempt implements RecognitionListener {
        final long id;
        final String language;
        SpeechRecognizer recognizer;

        Attempt(long id, String language) {
            this.id = id;
            this.language = language;
        }

        void start() {
            try {
                // EXTRA_PREFER_OFFLINE is only a hint. Never bind the general recognizer.
                if (Build.VERSION.SDK_INT < 31) {
                    end("error", "On-device dictation needs Android 12 or later.");
                    return;
                }
                if (!SpeechRecognizer.isOnDeviceRecognitionAvailable(activity)) {
                    end("error", UNAVAILABLE);
                    return;
                }
                if (!hasPermission()) {
                    activity.requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, REQUEST);
                    return;
                }
                recognizer = SpeechRecognizer.createOnDeviceSpeechRecognizer(activity);
                recognizer.setRecognitionListener(this);
                recognizer.startListening(new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
                        .putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
                        .putExtra(RecognizerIntent.EXTRA_LANGUAGE, language.isEmpty() ? Locale.getDefault().toLanguageTag() : language)
                        .putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true));
            } catch (RuntimeException error) {
                end("error", UNAVAILABLE);
            }
        }

        void finish() {
            try {
                if (recognizer != null) recognizer.stopListening();
            } catch (RuntimeException error) {
                end("error", "Dictation stopped. Try again.");
            }
        }

        void end(String state, String text) {
            if (current != this) return;
            current = null;
            if (recognizer != null) {
                if (state.equals("cancelled")) recognizer.cancel();
                recognizer.destroy();
            }
            event(id, state, text);
        }

        private String best(Bundle results) {
            var matches = results == null ? null : results.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION);
            return matches == null || matches.isEmpty() ? null : matches.get(0);
        }

        @Override public void onReadyForSpeech(Bundle params) {
            if (current == this) event(id, "listening", null);
        }
        @Override public void onPartialResults(Bundle results) {
            String text = best(results);
            if (current == this && text != null) event(id, "partial", text);
        }
        @Override public void onEndOfSpeech() {
            if (current == this) event(id, "finishing", null);
        }
        @Override public void onResults(Bundle results) {
            end("final", best(results));
        }
        @Override public void onError(int code) {
            end("error", switch (code) {
                case SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> PERMISSION;
                case SpeechRecognizer.ERROR_NO_MATCH, SpeechRecognizer.ERROR_SPEECH_TIMEOUT ->
                        "No speech detected. Try again.";
                case SpeechRecognizer.ERROR_LANGUAGE_NOT_SUPPORTED, SpeechRecognizer.ERROR_LANGUAGE_UNAVAILABLE ->
                        "Install the offline speech language in Settings or change the dictation language in Terminal preferences.";
                case SpeechRecognizer.ERROR_RECOGNIZER_BUSY, SpeechRecognizer.ERROR_AUDIO ->
                        "Microphone busy. Try again.";
                default -> "Couldn’t recognize speech on this phone. Try again.";
            });
        }
        @Override public void onBeginningOfSpeech() {
            if (current == this) event(id, "listening", null);
        }
        @Override public void onRmsChanged(float rms) {}
        @Override public void onBufferReceived(byte[] data) {}
        @Override public void onEvent(int type, Bundle params) {}
    }
}
