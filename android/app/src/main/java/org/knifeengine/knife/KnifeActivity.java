package org.knifeengine.knife;

import android.os.Bundle;
import android.os.Process;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.WindowInsets;
import android.view.WindowInsetsController;

import androidx.appcompat.app.AlertDialog;

import com.google.androidgamesdk.GameActivity;

public final class KnifeActivity extends GameActivity {
    private ControllerInput controllerInput;
    private AlertDialog startupError;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        controllerInput = new ControllerInput(this);
        hideSystemBars();
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (controllerInput != null) {
            controllerInput.resume(hasWindowFocus());
        }
    }

    @Override
    protected void onPause() {
        if (controllerInput != null) {
            controllerInput.pause();
        }
        super.onPause();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (controllerInput != null) {
            controllerInput.focusChanged(hasFocus);
        }
        if (hasFocus) {
            hideSystemBars();
        }
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        // Handled here: GameActivity's native key handler consumes Back, so onBackPressed never runs.
        if (event.getKeyCode() == KeyEvent.KEYCODE_BACK) {
            if (event.getAction() == KeyEvent.ACTION_UP && !event.isCanceled()) {
                ControllerInput.systemBack();
            }
            return true;
        }
        return (controllerInput != null && controllerInput.dispatchKeyEvent(event))
                || super.dispatchKeyEvent(event);
    }

    @Override
    public boolean dispatchGenericMotionEvent(MotionEvent event) {
        return (controllerInput != null && controllerInput.dispatchGenericMotionEvent(event))
                || super.dispatchGenericMotionEvent(event);
    }

    @Override
    protected void onDestroy() {
        if (controllerInput != null) {
            controllerInput.destroy();
            controllerInput = null;
        }
        if (startupError != null) {
            startupError.dismiss();
            startupError = null;
        }
        super.onDestroy();
        // GameActivity has joined the native game thread. The next launch needs a fresh winit event loop.
        Process.killProcess(Process.myPid());
    }

    // Called by android_main on the game thread.
    public void showStartupError(String message) {
        runOnUiThread(() -> {
            if (isFinishing() || isDestroyed() || startupError != null) {
                return;
            }
            startupError = new AlertDialog.Builder(this)
                    .setTitle("Knife could not start")
                    .setMessage(message)
                    .setPositiveButton("Close", (dialog, which) -> finish())
                    .setCancelable(false)
                    .show();
        });
    }

    private void hideSystemBars() {
        WindowInsetsController insets = getWindow().getInsetsController();
        if (insets != null) {
            insets.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            insets.hide(WindowInsets.Type.systemBars());
        }
    }
}
