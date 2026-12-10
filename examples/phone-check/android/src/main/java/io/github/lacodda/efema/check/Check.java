package io.github.lacodda.efema.check;

import android.app.Activity;
import android.app.Instrumentation;
import android.content.Context;
import android.os.Bundle;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/** Runs the check in an app's own process, and reports what it said. */
public final class Check extends Instrumentation {
    private static final String CERTIFICATES = "certificates";

    private static native String run(Context context, String dir, String certificates);

    @Override
    public void onCreate(Bundle arguments) {
        super.onCreate(arguments);
        start();
    }

    @Override
    public void onStart() {
        super.onStart();
        waitForIdleSync();
        Bundle result = new Bundle();
        try {
            System.loadLibrary("phone_check");
            Context context = getTargetContext();
            // Where an app keeps the state: its own storage, outside backups.
            File dir = new File(context.getNoBackupFilesDir(), "check-" + System.nanoTime());
            if (!dir.mkdirs()) throw new IOException("cannot make " + dir);
            result.putString("check", run(context, dir.getPath(), certificates(context).getPath()));
            finish(Activity.RESULT_OK, result);
        } catch (Throwable thrown) {
            result.putString("check", "failed: " + thrown);
            finish(Activity.RESULT_CANCELED, result);
        }
    }

    /** The certificates the app carries, as files. */
    private static File certificates(Context context) throws IOException {
        File dir = new File(context.getCacheDir(), CERTIFICATES);
        if (!dir.isDirectory() && !dir.mkdirs()) throw new IOException("cannot make " + dir);
        for (String name : context.getAssets().list(CERTIFICATES)) {
            try (InputStream from = context.getAssets().open(CERTIFICATES + "/" + name);
                    OutputStream to = new FileOutputStream(new File(dir, name))) {
                byte[] buffer = new byte[8192];
                for (int read = from.read(buffer); read > 0; read = from.read(buffer)) {
                    to.write(buffer, 0, read);
                }
            }
        }
        return dir;
    }
}
