package com.sloppaint.app;

import android.app.Activity;
import android.app.NativeActivity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.util.Log;
import android.view.MotionEvent;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;

public class SlopPaintActivity extends NativeActivity {
    static {
        System.loadLibrary("app_shell");
    }

    private static final String TAG = "SlopPaintActivity";
    private static final int REQUEST_BASE = 7100;
    private static final int KIND_OPEN_BRUSH = 0;
    private static final int KIND_OPEN_BRUSH_TIP_IMAGE = 18;
    private static final int KIND_OPEN_BRUSH_GRAIN_IMAGE = 19;
    private static final int KIND_OPEN_CANVAS_BG_TEXTURE = 20;
    private static final int KIND_OPEN_FONT_FILE = 21;
    private static final int KIND_SAVE_BRUSH = 22;
    private static final int KIND_SAVE_BRUSH_PACK = 23;
    private static final int KIND_OPEN_REF_PANEL = 24;
    private static final int KIND_SAVE_REF_PANEL = 25;
    private static final int KIND_SAVE_TIMELAPSE_MP4 = 26;
    private static final int KIND_SAVE_TIMELAPSE_GIF = 27;
    private static final int MAX_DIALOG_KIND = KIND_SAVE_TIMELAPSE_GIF;
    private static final int KIND_PICK_BRUSH_DIR = 1;
    private static final int KIND_OPEN_PSD = 2;
    private static final int KIND_SAVE_PSD = 3;
    private static final int KIND_OPEN_SLOP = 4;
    private static final int KIND_SAVE_SLOP = 5;
    private static final int KIND_EXPORT_LAYERS_ZIP = 6;
    private static final int KIND_OPEN_MODEL_3D = 7;
    private static final int KIND_PICK_ANIM_DIR = 8;
    private static final int KIND_IMPORT_CANVAS_IMAGE = 9;
    private static final int KIND_OPEN_REFERENCE_IMAGE = 10;
    private static final int KIND_SAVE_PNG = 11;
    private static final int KIND_OPEN_ASEPRITE = 12;
    private static final int KIND_OPEN_3DSLOP = 13;
    private static final int KIND_SAVE_3DSLOP = 14;
    private static final int KIND_NEW_3DSLOP_MODEL = 15;
    private static final int KIND_SAVE_GIF = 16;
    private static final int KIND_SAVE_3D_RENDER_PNG = 17;

    private static volatile SlopPaintActivity currentInstance;
    private static final AtomicInteger importSeq = new AtomicInteger(1);

    private static native void nativeOnFileDialogResult(
        int kindId,
        boolean cancelled,
        String localPath,
        String contentUri,
        String errorMessage
    );

    private static native void nativeOnStylusTilt(
        float tiltRad,
        float orientationRad,
        boolean active
    );

    @Override
    public boolean dispatchTouchEvent(MotionEvent ev) {
        if (ev != null) {
            int action = ev.getActionMasked();
            if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                nativeOnStylusTilt(0f, 0f, false);
            } else {
                int idx = ev.getActionIndex();
                int ptrCount = ev.getPointerCount();
                int skipIdx = (action == MotionEvent.ACTION_POINTER_UP) ? idx : -1;
                int bestIdx = -1;
                if (idx >= 0 && idx < ptrCount && idx != skipIdx) {
                    int tt = ev.getToolType(idx);
                    if (tt == MotionEvent.TOOL_TYPE_STYLUS || tt == MotionEvent.TOOL_TYPE_ERASER) {
                        bestIdx = idx;
                    }
                }
                if (bestIdx < 0) {
                    for (int i = 0; i < ptrCount; i++) {
                        if (i == skipIdx) {
                            continue;
                        }
                        int tt = ev.getToolType(i);
                        if (tt == MotionEvent.TOOL_TYPE_STYLUS || tt == MotionEvent.TOOL_TYPE_ERASER) {
                            bestIdx = i;
                            break;
                        }
                    }
                }
                if (bestIdx >= 0) {
                    float tiltRad = ev.getAxisValue(MotionEvent.AXIS_TILT, bestIdx);
                    float orientRad = ev.getAxisValue(MotionEvent.AXIS_ORIENTATION, bestIdx);
                    nativeOnStylusTilt(tiltRad, orientRad, true);
                } else if (action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_POINTER_UP) {
                    nativeOnStylusTilt(0f, 0f, false);
                }
            }
        }
        return super.dispatchTouchEvent(ev);
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        currentInstance = this;
        super.onCreate(savedInstanceState);
    }

    @Override
    protected void onResume() {
        currentInstance = this;
        super.onResume();
    }

    @Override
    protected void onDestroy() {
        if (currentInstance == this) {
            currentInstance = null;
        }
        super.onDestroy();
    }

    public static void setClipboardText(final String text) {
        final SlopPaintActivity act = currentInstance;
        if (act == null || act.isFinishing()) {
            return;
        }
        act.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    ClipboardManager cm = (ClipboardManager) act.getSystemService(Context.CLIPBOARD_SERVICE);
                    if (cm != null) {
                        cm.setPrimaryClip(ClipData.newPlainText("SlopPaint", text != null ? text : ""));
                    }
                } catch (Throwable t) {
                    Log.w(TAG, "Failed writing clipboard", t);
                }
            }
        });
    }

    public static String getClipboardText() {
        final SlopPaintActivity act = currentInstance;
        if (act == null || act.isFinishing()) {
            return "";
        }
        final AtomicReference<String> out = new AtomicReference<>("");
        final CountDownLatch latch = new CountDownLatch(1);
        act.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    ClipboardManager cm = (ClipboardManager) act.getSystemService(Context.CLIPBOARD_SERVICE);
                    if (cm != null && cm.hasPrimaryClip()) {
                        ClipData clip = cm.getPrimaryClip();
                        if (clip != null && clip.getItemCount() > 0) {
                            CharSequence cs = clip.getItemAt(0).coerceToText(act);
                            if (cs != null) {
                                out.set(cs.toString());
                            }
                        }
                    }
                } catch (Throwable t) {
                    Log.w(TAG, "Failed reading clipboard", t);
                } finally {
                    latch.countDown();
                }
            }
        });
        try {
            latch.await(500, TimeUnit.MILLISECONDS);
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        }
        String res = out.get();
        return res != null ? res : "";
    }

    public static String launchFilePicker(final int kindId, final String defaultName) {
        final SlopPaintActivity act = currentInstance;
        if (act == null || act.isFinishing()) {
            return "Android activity is not active";
        }
        act.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    Intent intent = buildPickerIntent(kindId, defaultName);
                    act.startActivityForResult(intent, REQUEST_BASE + kindId);
                } catch (Throwable t) {
                    String msg = t.getMessage();
                    nativeOnFileDialogResult(
                        kindId,
                        false,
                        "",
                        "",
                        msg != null && !msg.isEmpty() ? msg : t.getClass().getSimpleName()
                    );
                }
            }
        });
        return "";
    }

    private static Intent buildPickerIntent(int kindId, String defaultName) {
        String title = nonEmptyOr(defaultName, defaultFileNameForKind(kindId));
        switch (kindId) {
            case KIND_PICK_BRUSH_DIR:
            case KIND_PICK_ANIM_DIR: {
                Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
                i.addFlags(
                    Intent.FLAG_GRANT_READ_URI_PERMISSION
                        | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                        | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
                        | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION
                );
                return i;
            }
            case KIND_SAVE_PSD: {
                Intent i = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("application/octet-stream");
                i.putExtra(Intent.EXTRA_TITLE, title);
                return i;
            }
            case KIND_SAVE_SLOP:
            case KIND_SAVE_3DSLOP:
            case KIND_SAVE_BRUSH:
            case KIND_SAVE_BRUSH_PACK:
            case KIND_SAVE_REF_PANEL: {
                Intent i = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("application/octet-stream");
                i.putExtra(Intent.EXTRA_TITLE, title);
                return i;
            }
            case KIND_EXPORT_LAYERS_ZIP: {
                Intent i = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("application/zip");
                i.putExtra(Intent.EXTRA_TITLE, title);
                return i;
            }
            case KIND_SAVE_PNG:
            case KIND_SAVE_3D_RENDER_PNG: {
                Intent i = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("image/png");
                i.putExtra(Intent.EXTRA_TITLE, title);
                return i;
            }
            case KIND_SAVE_GIF:
            case KIND_SAVE_TIMELAPSE_GIF: {
                Intent i = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("image/gif");
                i.putExtra(Intent.EXTRA_TITLE, title);
                return i;
            }
            case KIND_SAVE_TIMELAPSE_MP4: {
                Intent i = new Intent(Intent.ACTION_CREATE_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("video/mp4");
                i.putExtra(Intent.EXTRA_TITLE, title);
                return i;
            }
            case KIND_IMPORT_CANVAS_IMAGE:
            case KIND_OPEN_REFERENCE_IMAGE:
            case KIND_OPEN_BRUSH_TIP_IMAGE:
            case KIND_OPEN_BRUSH_GRAIN_IMAGE:
            case KIND_OPEN_CANVAS_BG_TEXTURE: {
                Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("image/*");
                i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
                return i;
            }
            case KIND_OPEN_BRUSH:
            case KIND_OPEN_PSD:
            case KIND_OPEN_SLOP:
            case KIND_OPEN_ASEPRITE:
            case KIND_OPEN_MODEL_3D:
            case KIND_NEW_3DSLOP_MODEL:
            case KIND_OPEN_3DSLOP:
            case KIND_OPEN_FONT_FILE:
            case KIND_OPEN_REF_PANEL: {
                // These formats lack uniform MIME types on Android, so SAF offers all files
                // and ensureDefaultExtension preserves/adds a safe suffix.
                Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("*/*");
                i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
                return i;
            }
            default: {
                Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.setType("*/*");
                i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
                return i;
            }
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode < REQUEST_BASE || requestCode > REQUEST_BASE + MAX_DIALOG_KIND) {
            return;
        }
        final int kindId = requestCode - REQUEST_BASE;
        if (resultCode != Activity.RESULT_OK || data == null || data.getData() == null) {
            nativeOnFileDialogResult(kindId, true, "", "", "");
            return;
        }
        final Uri uri = data.getData();
        final int flags = data.getFlags()
            & (Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        try {
            if (flags != 0) {
                getContentResolver().takePersistableUriPermission(uri, flags);
            }
        } catch (Throwable ignored) {
        }

        Thread worker = new Thread(new Runnable() {
            @Override
            public void run() {
                handlePickedUri(kindId, uri);
            }
        }, "sloppaint-saf-io");
        worker.setDaemon(true);
        worker.start();
    }

    private void handlePickedUri(int kindId, Uri uri) {
        try {
            if (kindId == KIND_PICK_BRUSH_DIR) {
                int id = importSeq.getAndIncrement();
                File destDir = new File(new File(getCacheDir(), "saf_tree/" + id), "brush_dir");
                if (!destDir.mkdirs() && !destDir.isDirectory()) {
                    throw new IllegalStateException("Cannot create staging directory");
                }
                long[] totalBytes = new long[]{0L};
                int[] fileCount = new int[]{0};
                String rootDocId = DocumentsContract.getTreeDocumentId(uri);
                copyTreeRecursive(uri, rootDocId, destDir, 0, totalBytes, fileCount);
                nativeOnFileDialogResult(kindId, false, destDir.getAbsolutePath(), uri.toString(), "");
                return;
            }

            if (kindId == KIND_PICK_ANIM_DIR) {
                File exportDir = new File(getFilesDir(), "anim_export");
                if (!exportDir.mkdirs() && !exportDir.isDirectory()) {
                    throw new IllegalStateException("Cannot create animation staging directory");
                }
                nativeOnFileDialogResult(kindId, false, exportDir.getAbsolutePath(), uri.toString(), "");
                return;
            }

            String displayName = sanitizeFileName(queryDisplayName(uri, defaultFileNameForKind(kindId)));
            displayName = ensureDefaultExtension(kindId, displayName);

            if (kindId == KIND_SAVE_PSD
                || kindId == KIND_SAVE_SLOP
                || kindId == KIND_SAVE_3DSLOP
                || kindId == KIND_EXPORT_LAYERS_ZIP
                || kindId == KIND_SAVE_PNG
                || kindId == KIND_SAVE_3D_RENDER_PNG
                || kindId == KIND_SAVE_GIF
                || kindId == KIND_SAVE_BRUSH
                || kindId == KIND_SAVE_BRUSH_PACK
                || kindId == KIND_SAVE_REF_PANEL
                || kindId == KIND_SAVE_TIMELAPSE_MP4
                || kindId == KIND_SAVE_TIMELAPSE_GIF) {
                int id = importSeq.getAndIncrement();
                File exportDir = new File(getCacheDir(), "saf_export/" + id);
                if (!exportDir.mkdirs() && !exportDir.isDirectory()) {
                    throw new IllegalStateException("Cannot create save staging directory");
                }
                File staged = new File(exportDir, displayName);
                nativeOnFileDialogResult(kindId, false, staged.getAbsolutePath(), uri.toString(), "");
                return;
            }

            int id = importSeq.getAndIncrement();
            File importDir = new File(getCacheDir(), "saf_import/" + id);
            if (!importDir.mkdirs() && !importDir.isDirectory()) {
                throw new IllegalStateException("Cannot create import staging directory");
            }
            File staged = new File(importDir, displayName);
            try (InputStream in = getContentResolver().openInputStream(uri);
                 OutputStream out = new FileOutputStream(staged)) {
                if (in == null) {
                    throw new IllegalStateException("ContentResolver returned null InputStream");
                }
                copyStream(in, out);
            }
            nativeOnFileDialogResult(kindId, false, staged.getAbsolutePath(), uri.toString(), "");
        } catch (Throwable t) {
            Log.e(TAG, "handlePickedUri failed for kind=" + kindId + " uri=" + uri, t);
            String msg = t.getMessage();
            try {
                nativeOnFileDialogResult(
                    kindId,
                    false,
                    "",
                    "",
                    msg != null && !msg.isEmpty() ? msg : t.getClass().getSimpleName()
                );
            } catch (Throwable inner) {
                Log.e(TAG, "nativeOnFileDialogResult failed in error handler", inner);
            }
        }
    }

    private void copyTreeRecursive(
        Uri treeUri,
        String parentDocId,
        File destDir,
        int depth,
        long[] totalBytes,
        int[] fileCount
    ) throws Exception {
        if (depth > 6 || fileCount[0] >= 512 || totalBytes[0] >= 256L * 1024L * 1024L) {
            return;
        }
        ContentResolver resolver = getContentResolver();
        Uri childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentDocId);
        String[] projection = new String[]{
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE
        };
        try (Cursor cursor = resolver.query(childrenUri, projection, null, null, null)) {
            if (cursor == null) {
                return;
            }
            while (cursor.moveToNext()) {
                if (fileCount[0] >= 512 || totalBytes[0] >= 256L * 1024L * 1024L) {
                    break;
                }
                String docId = cursor.getString(0);
                String name = sanitizeFileName(cursor.getString(1));
                String mime = cursor.getString(2);
                if (docId == null || name.isEmpty()) {
                    continue;
                }
                if (DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)) {
                    File sub = new File(destDir, name);
                    if (sub.mkdirs() || sub.isDirectory()) {
                        copyTreeRecursive(treeUri, docId, sub, depth + 1, totalBytes, fileCount);
                    }
                } else {
                    Uri docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, docId);
                    File outFile = new File(destDir, name);
                    try (InputStream in = resolver.openInputStream(docUri);
                         OutputStream out = new FileOutputStream(outFile)) {
                        if (in != null) {
                            totalBytes[0] += copyStream(in, out);
                            fileCount[0] += 1;
                        }
                    }
                }
            }
        }
    }

    public static String writeFileToContentUri(String localPath, String uriStr) {
        SlopPaintActivity act = currentInstance;
        if (act == null) {
            return "Android activity unavailable";
        }
        try {
            ContentResolver resolver = act.getContentResolver();
            Uri uri = Uri.parse(uriStr);
            OutputStream out;
            try {
                out = resolver.openOutputStream(uri, "wt");
            } catch (Throwable ignored) {
                out = resolver.openOutputStream(uri, "w");
            }
            if (out == null) {
                return "Failed to open Android destination stream";
            }
            try (InputStream in = new FileInputStream(new File(localPath));
                 OutputStream managedOut = out) {
                copyStream(in, managedOut);
            }
            return "";
        } catch (Throwable t) {
            String msg = t.getMessage();
            return msg != null && !msg.isEmpty() ? msg : t.getClass().getSimpleName();
        }
    }

    public static String writeFileToTreeUri(
        String treeUriStr,
        String fileName,
        String mimeType,
        String localPath
    ) {
        SlopPaintActivity act = currentInstance;
        if (act == null) {
            return "Android activity unavailable";
        }
        try {
            ContentResolver resolver = act.getContentResolver();
            Uri treeUri = Uri.parse(treeUriStr);
            String rootDocId = DocumentsContract.getTreeDocumentId(treeUri);
            Uri parentUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, rootDocId);
            String safeName = sanitizeFileName(fileName);

            Uri childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, rootDocId);
            Uri existing = null;
            try (Cursor cursor = resolver.query(
                childrenUri,
                new String[]{
                    DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                    DocumentsContract.Document.COLUMN_DISPLAY_NAME
                },
                null,
                null,
                null
            )) {
                if (cursor != null) {
                    while (cursor.moveToNext()) {
                        if (safeName.equals(cursor.getString(1))) {
                            existing = DocumentsContract.buildDocumentUriUsingTree(treeUri, cursor.getString(0));
                            break;
                        }
                    }
                }
            }

            Uri targetUri = existing;
            if (targetUri == null) {
                targetUri = DocumentsContract.createDocument(resolver, parentUri, mimeType, safeName);
            }
            if (targetUri == null) {
                return "Unable to create document in selected folder";
            }
            OutputStream out;
            try {
                out = resolver.openOutputStream(targetUri, "wt");
            } catch (Throwable ignored) {
                out = resolver.openOutputStream(targetUri, "w");
            }
            if (out == null) {
                return "Unable to open folder output stream";
            }
            try (InputStream in = new FileInputStream(new File(localPath));
                 OutputStream managedOut = out) {
                copyStream(in, managedOut);
            }
            return "";
        } catch (Throwable t) {
            String msg = t.getMessage();
            return msg != null && !msg.isEmpty() ? msg : t.getClass().getSimpleName();
        }
    }

    private String queryDisplayName(Uri uri, String fallback) {
        try (Cursor cursor = getContentResolver().query(
            uri,
            new String[]{OpenableColumns.DISPLAY_NAME},
            null,
            null,
            null
        )) {
            if (cursor != null && cursor.moveToFirst()) {
                String name = cursor.getString(0);
                if (name != null && !name.trim().isEmpty()) {
                    return name.trim();
                }
            }
        } catch (Throwable ignored) {
        }
        String last = uri.getLastPathSegment();
        if (last != null && !last.trim().isEmpty()) {
            int slash = last.lastIndexOf('/');
            String tail = slash >= 0 ? last.substring(slash + 1) : last;
            if (!tail.isEmpty()) {
                return tail;
            }
        }
        return fallback;
    }

    private static String sanitizeFileName(String raw) {
        if (raw == null) {
            return "file";
        }
        String cleaned = raw.replace('/', '_').replace('\\', '_').trim();
        if (cleaned.isEmpty() || ".".equals(cleaned) || "..".equals(cleaned)) {
            return "file";
        }
        return cleaned;
    }

    private static String ensureDefaultExtension(int kindId, String name) {
        if (name.indexOf('.') >= 0) {
            return name;
        }
        switch (kindId) {
            case KIND_SAVE_PSD:
            case KIND_OPEN_PSD:
                return name + ".psd";
            case KIND_SAVE_SLOP:
            case KIND_OPEN_SLOP:
                return name + ".slop";
            case KIND_EXPORT_LAYERS_ZIP:
                return name + ".zip";
            case KIND_IMPORT_CANVAS_IMAGE:
            case KIND_OPEN_REFERENCE_IMAGE:
            case KIND_OPEN_BRUSH_TIP_IMAGE:
            case KIND_OPEN_BRUSH_GRAIN_IMAGE:
            case KIND_OPEN_CANVAS_BG_TEXTURE:
            case KIND_SAVE_PNG:
            case KIND_SAVE_3D_RENDER_PNG:
                return name + ".png";
            case KIND_SAVE_GIF:
            case KIND_SAVE_TIMELAPSE_GIF:
                return name + ".gif";
            case KIND_SAVE_TIMELAPSE_MP4:
                return name + ".mp4";
            case KIND_OPEN_ASEPRITE:
                return name + ".aseprite";
            case KIND_OPEN_3DSLOP:
            case KIND_SAVE_3DSLOP:
                return name + ".3dslop";
            case KIND_OPEN_BRUSH:
                return name + ".sut";
            case KIND_OPEN_MODEL_3D:
            case KIND_NEW_3DSLOP_MODEL:
                return name + ".obj";
            case KIND_OPEN_FONT_FILE:
                return name + ".ttf";
            case KIND_SAVE_BRUSH:
            case KIND_SAVE_BRUSH_PACK:
                return name + ".slopbrush";
            case KIND_OPEN_REF_PANEL:
            case KIND_SAVE_REF_PANEL:
                return name + ".sloppanel";
            default:
                return name;
        }
    }

    private static String defaultFileNameForKind(int kindId) {
        switch (kindId) {
            case KIND_OPEN_BRUSH:
                return "brush.slopbrush";
            case KIND_SAVE_BRUSH:
                return "brush.slopbrush";
            case KIND_SAVE_BRUSH_PACK:
                return "brushes.slopbrush";
            case KIND_OPEN_REF_PANEL:
            case KIND_SAVE_REF_PANEL:
                return "board.sloppanel";
            case KIND_OPEN_PSD:
            case KIND_SAVE_PSD:
                return "artwork.psd";
            case KIND_OPEN_SLOP:
            case KIND_SAVE_SLOP:
                return "project.slop";
            case KIND_EXPORT_LAYERS_ZIP:
                return "layers.zip";
            case KIND_SAVE_PNG:
            case KIND_SAVE_3D_RENDER_PNG:
                return "artwork.png";
            case KIND_SAVE_GIF:
                return "turntable.gif";
            case KIND_SAVE_TIMELAPSE_MP4:
                return "timelapse.mp4";
            case KIND_SAVE_TIMELAPSE_GIF:
                return "timelapse.gif";
            case KIND_OPEN_ASEPRITE:
                return "sprite.aseprite";
            case KIND_OPEN_MODEL_3D:
            case KIND_NEW_3DSLOP_MODEL:
                return "model.obj";
            case KIND_OPEN_3DSLOP:
            case KIND_SAVE_3DSLOP:
                return "model.3dslop";
            case KIND_IMPORT_CANVAS_IMAGE:
            case KIND_OPEN_REFERENCE_IMAGE:
                return "image.png";
            case KIND_OPEN_BRUSH_TIP_IMAGE:
                return "tip.png";
            case KIND_OPEN_BRUSH_GRAIN_IMAGE:
                return "grain.png";
            case KIND_OPEN_CANVAS_BG_TEXTURE:
                return "bg_texture.png";
            case KIND_OPEN_FONT_FILE:
                return "font.ttf";
            default:
                return "file";
        }
    }

    private static String nonEmptyOr(String value, String fallback) {
        if (value == null || value.trim().isEmpty()) {
            return fallback;
        }
        File f = new File(value.trim());
        String base = f.getName();
        return base.isEmpty() ? fallback : base;
    }

    private static long copyStream(InputStream in, OutputStream out) throws Exception {
        byte[] buf = new byte[65536];
        long total = 0L;
        int n;
        while ((n = in.read(buf)) >= 0) {
            if (n > 0) {
                out.write(buf, 0, n);
                total += n;
            }
        }
        out.flush();
        return total;
    }
}
