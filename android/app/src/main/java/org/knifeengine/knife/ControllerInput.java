package org.knifeengine.knife;

import android.content.Context;
import android.hardware.input.InputManager;
import android.os.Handler;
import android.os.Looper;
import android.util.SparseArray;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;

/** Reads Android controller events on the Activity thread and forwards them to the game thread. */
final class ControllerInput implements InputManager.InputDeviceListener {
    private final InputManager inputManager;
    private final SparseArray<Joystick> joysticks = new SparseArray<>();
    private boolean resumed;
    private boolean focused;

    ControllerInput(Context context) {
        inputManager = context.getSystemService(InputManager.class);
        inputManager.registerInputDeviceListener(this, new Handler(Looper.getMainLooper()));
    }

    void resume(boolean hasFocus) {
        focused = hasFocus;
        resumed = true;
        nativePaused(false);
    }

    void pause() {
        resumed = false;
        nativePaused(true);
    }

    void focusChanged(boolean hasFocus) {
        focused = hasFocus;
        if (!hasFocus) {
            nativeReset();
        }
    }

    void destroy() {
        resumed = false;
        inputManager.unregisterInputDeviceListener(this);
        nativeDestroyed();
    }

    static void systemBack() {
        nativeBack();
    }

    boolean dispatchKeyEvent(KeyEvent event) {
        InputDevice device = event.getDevice();
        if (!event.isFromSource(InputDevice.SOURCE_DPAD)
                && !controllerSource(event.getSource())
                && (device == null || !controllerSource(device.getSources()))) {
            return false;
        }
        int action = event.getAction();
        boolean down = action == KeyEvent.ACTION_DOWN;
        boolean dispatch = resumed && focused && (action == KeyEvent.ACTION_UP
                || (down && event.getRepeatCount() == 0 && !event.isCanceled()));
        return nativeKey(event.getDeviceId(), event.getKeyCode(), down, dispatch);
    }

    boolean dispatchGenericMotionEvent(MotionEvent event) {
        if (event.getActionMasked() != MotionEvent.ACTION_MOVE
                || !event.isFromSource(InputDevice.SOURCE_JOYSTICK)) {
            return false;
        }
        InputDevice device = event.getDevice();
        if (resumed && focused && device != null) {
            Joystick joystick = joysticks.get(device.getId());
            if (joystick == null || joystick.source != event.getSource()) {
                joystick = new Joystick(device, event.getSource());
                joysticks.put(device.getId(), joystick);
            }
            for (int i = 0; i < event.getHistorySize(); i++) {
                joystick.send(event, i);
            }
            joystick.send(event, -1);
        }
        return true;
    }

    @Override
    public void onInputDeviceAdded(int deviceId) {}

    @Override
    public void onInputDeviceChanged(int deviceId) {
        // Read the axis ranges again. Held buttons stay held: controllers report changes (a battery level, a
        // new configuration) while in use.
        joysticks.remove(deviceId);
    }

    @Override
    public void onInputDeviceRemoved(int deviceId) {
        joysticks.remove(deviceId);
        nativeRemoved(deviceId);
    }

    private static boolean controllerSource(int sources) {
        return (sources & InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD
                || (sources & InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK;
    }

    private static final class Joystick {
        private final int source;
        private final InputDevice.MotionRange x;
        private final InputDevice.MotionRange y;
        private final InputDevice.MotionRange rx;
        private final InputDevice.MotionRange ry;
        private final InputDevice.MotionRange hatX;
        private final InputDevice.MotionRange hatY;
        private final InputDevice.MotionRange leftTrigger;
        private final InputDevice.MotionRange rightTrigger;
        private final InputDevice.MotionRange brake;
        private final InputDevice.MotionRange gas;
        private final InputDevice.MotionRange leftTriggerFallback;
        private final InputDevice.MotionRange rightTriggerFallback;

        Joystick(InputDevice device, int source) {
            this.source = source;
            x = range(device, source, MotionEvent.AXIS_X);
            y = range(device, source, MotionEvent.AXIS_Y);
            InputDevice.MotionRange z = range(device, source, MotionEvent.AXIS_Z);
            InputDevice.MotionRange rz = range(device, source, MotionEvent.AXIS_RZ);
            // Android's standard right stick uses Z/RZ. Some devices report RX/RY instead,
            // with a unipolar Z/RZ pair for the triggers.
            if (isCentered(z) && isCentered(rz)) {
                rx = z;
                ry = rz;
            } else {
                rx = range(device, source, MotionEvent.AXIS_RX);
                ry = range(device, source, MotionEvent.AXIS_RY);
            }
            hatX = range(device, source, MotionEvent.AXIS_HAT_X);
            hatY = range(device, source, MotionEvent.AXIS_HAT_Y);
            leftTrigger = range(device, source, MotionEvent.AXIS_LTRIGGER);
            rightTrigger = range(device, source, MotionEvent.AXIS_RTRIGGER);
            brake = range(device, source, MotionEvent.AXIS_BRAKE);
            gas = range(device, source, MotionEvent.AXIS_GAS);
            leftTriggerFallback = isCentered(z) ? null : z;
            rightTriggerFallback = isCentered(rz) ? null : rz;
        }

        void send(MotionEvent event, int history) {
            nativeMotion(event.getDeviceId(), centered(event, history, x), centered(event, history, y),
                    centered(event, history, rx), centered(event, history, ry),
                    centered(event, history, hatX), centered(event, history, hatY),
                    Math.max(trigger(event, history, leftTrigger),
                            Math.max(trigger(event, history, brake), trigger(event, history, leftTriggerFallback))),
                    Math.max(trigger(event, history, rightTrigger),
                            Math.max(trigger(event, history, gas), trigger(event, history, rightTriggerFallback))));
        }
    }

    private static InputDevice.MotionRange range(InputDevice device, int source, int axis) {
        InputDevice.MotionRange range = device.getMotionRange(axis, source);
        return range != null ? range : device.getMotionRange(axis);
    }

    private static boolean isCentered(InputDevice.MotionRange range) {
        return range != null && range.getMin() < 0 && range.getMax() > 0;
    }

    private static float read(MotionEvent event, int history, InputDevice.MotionRange range) {
        int axis = range.getAxis();
        return history >= 0 ? event.getHistoricalAxisValue(axis, history) : event.getAxisValue(axis);
    }

    private static float centered(MotionEvent event, int history, InputDevice.MotionRange range) {
        if (!isCentered(range)) {
            return 0;
        }
        float value = read(event, history, range);
        if (!Float.isFinite(value) || Math.abs(value) <= range.getFlat()) {
            return 0;
        }
        float scale = value < 0 ? -range.getMin() : range.getMax();
        return Math.max(-1, Math.min(1, value / scale));
    }

    private static float trigger(MotionEvent event, int history, InputDevice.MotionRange range) {
        if (range == null || range.getRange() <= 0) {
            return 0;
        }
        float value = read(event, history, range);
        if (!Float.isFinite(value)) {
            return 0;
        }
        return Math.max(0, Math.min(1, (value - range.getMin()) / range.getRange()));
    }

    private static native boolean nativeKey(int device, int key, boolean pressed, boolean dispatch);
    private static native void nativeMotion(int device, float x, float y, float rx, float ry,
                                            float hx, float hy, float zl, float zr);
    private static native void nativeRemoved(int device);
    private static native void nativeReset();
    private static native void nativeBack();
    private static native void nativePaused(boolean paused);
    private static native void nativeDestroyed();
}
