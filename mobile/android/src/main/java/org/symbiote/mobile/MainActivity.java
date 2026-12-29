package org.symbiote.mobile;

import static java.nio.charset.StandardCharsets.UTF_8;

import android.app.*;
import android.content.*;
import android.os.*;
import android.security.keystore.*;
import android.util.Base64;
import android.view.*;
import android.widget.*;
import java.io.*;
import java.net.URL;
import java.nio.ByteBuffer;
import java.security.KeyStore;
import java.util.concurrent.*;
import javax.crypto.*;
import javax.crypto.spec.GCMParameterSpec;
import javax.net.ssl.HttpsURLConnection;
import org.json.*;

public final class MainActivity extends Activity {
    static {
        System.loadLibrary("symbiote");
    }
    private static native byte[] step(byte[] data);
    private final Handler ui = new Handler(Looper.getMainLooper());
    private final ExecutorService network = Executors.newFixedThreadPool(3);
    private volatile int generation;
    private boolean active;
    private String chosen, lastList = "";
    private SharedPreferences store;
    private LinearLayout root, pairing, paired, sessions, chat, review;
    private TextView code, identity, target, transcript, details;
    private Button send, cancel, file, approve;
    private EditText origin, segment, message;
    private JSONObject proposal;

    private static JSONObject json(Object... args) {
        JSONObject v = new JSONObject();
        try {
            for (int i = 0; i < args.length; i += 2) v.put((String) args[i], args[i + 1]);
        } catch (JSONException e) {
            throw new IllegalArgumentException(e);
        }
        return v;
    }
    private <T extends View> T add(LinearLayout parent, T child) {
        parent.addView(child, -1, -2);
        return child;
    }
    private LinearLayout group(LinearLayout parent) {
        LinearLayout g = add(parent, new LinearLayout(this));
        g.setOrientation(LinearLayout.VERTICAL);
        return g;
    }
    private TextView label(LinearLayout p, String text) {
        TextView t = add(p, new TextView(this));
        t.setTextSize(16);
        t.setText(text);
        t.setPadding(8, 12, 8, 12);
        return t;
    }
    private EditText field(LinearLayout p, String hint) {
        EditText e = add(p, new EditText(this));
        e.setHint(hint);
        e.setSingleLine();
        return e;
    }
    private Button button(LinearLayout p, String title, Runnable f) {
        Button b = add(p, new Button(this));
        b.setText(title);
        b.setAllCaps(false);
        b.setOnClickListener(v -> f.run());
        return b;
    }
    private void warn(String message) {
        Toast.makeText(this, message, Toast.LENGTH_SHORT).show();
    }
    @Override
    public void onCreate(Bundle b) {
        super.onCreate(b);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        store = getSharedPreferences("installation", MODE_PRIVATE);
        ScrollView scroll = new ScrollView(this);
        root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(40, 60, 40, 60);
        scroll.addView(root);
        setContentView(scroll);
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            v.setPadding(40, 40 + insets.getSystemWindowInsetTop(), 40,
                40 + insets.getSystemWindowInsetBottom());
            return insets;
        });
        label(root, "Symbiote").setTextSize(30);
        pairing = group(root);
        origin = field(pairing, "https://gateway.example.ts.net");
        segment = field(pairing, "Segment");
        button(pairing, "Pair Android phone",
            ()
                -> action("pair", "origin", origin.getText().toString(), "segment",
                    segment.getText().toString(), "label", "Android"));
        code = label(pairing, "");
        paired = group(root);
        identity = label(paired, "");
        file = button(paired, "Offer one text file", () -> {
            if (file.isActivated())
                action("disable");
            else
                new AlertDialog.Builder(this)
                    .setTitle("Offer a file once?")
                    .setMessage("Another paired client on your account can read the selected UTF-8 "
                                + "text (up to 8 KiB) through this gateway while this app is open.")
                    .setNegativeButton("Cancel", null)
                    .setPositiveButton("Choose file",
                        (d, i)
                            -> startActivityForResult(new Intent(Intent.ACTION_OPEN_DOCUMENT)
                                                          .addCategory(Intent.CATEGORY_OPENABLE)
                                                          .setType("text/*"),
                                1))
                    .show();
        });
        sessions = group(paired);
        chat = group(paired);
        button(chat, "All sessions", () -> action("back"));
        target = label(chat, "");
        transcript = label(chat, "");
        transcript.setTextIsSelectable(true);
        review = group(chat);
        label(review, "Review this action").setTextSize(21);
        details = label(review, "");
        approve = button(review, "Approve once", () -> decide(true));
        button(review, "Deny", () -> decide(false));
        message = field(chat, "Message");
        send = button(chat, "Send", () -> {
            action("send", "text", message.getText().toString());
            message.setText("");
        });
        cancel = button(chat, "Cancel run", () -> action("cancel"));
    }
    private void decide(boolean approve) {
        if (proposal != null)
            action("decide", "call", proposal.optString("call"), "approve", approve);
    }
    private static void show(View v, boolean visible) {
        v.setVisibility(visible ? View.VISIBLE : View.GONE);
    }
    private void render(JSONObject v) throws Exception {
        boolean signed = !v.isNull("client"), open = !v.isNull("session");
        show(pairing, !signed);
        show(paired, signed);
        show(chat, open);
        show(sessions, !open);
        String id = open ? v.getString("session") : "";
        if (!id.equals(store.getString("session", "")))
            store.edit().putString("session", id).apply();
        code.setText(v.optString("code").isEmpty()
                ? ""
                : "Confirm in your signed-in browser\n" + v.getString("code"));
        identity.setText(
            signed ? v.getString("actor") + "  ·  phone-" + v.getString("client") : "");
        file.setActivated(v.optBoolean("sharing"));
        file.setText(file.isActivated() ? "Stop sharing file" : "Offer one text file");
        JSONArray rows = v.getJSONArray("sessions");
        if (!lastList.equals(rows.toString())) {
            sessions.removeAllViews();
            lastList = rows.toString();
            label(sessions,
                rows.length() == 0 ? "Open a session from your paired terminal."
                                   : "Resume session");
            for (int i = 0; i < rows.length(); i++) {
                JSONObject row = rows.getJSONObject(i);
                String key = row.getString("session");
                button(sessions,
                    row.getString("worker") + " / " + row.getString("profile")
                        + (row.getBoolean("active") ? " · running" : "") + "\n" + key,
                    () -> action("open", "session", key));
            }
        }
        target.setText(v.optString("target"));
        String text = v.optString("transcript");
        if (!text.contentEquals(transcript.getText()))
            transcript.setText(text);
        show(send, !v.optBoolean("active"));
        show(message, !v.optBoolean("active"));
        show(cancel, v.optBoolean("active"));
        proposal = v.optJSONObject("review");
        show(review, proposal != null);
        approve.setText(proposal != null && "command-task".equals(proposal.optString("policy"))
                ? "Approve for this task" : "Approve once");
        details.setText(proposal == null ? ""
                                         : proposal.getString("tool") + " · "
                    + proposal.getString("limits") + "\n" + proposal.getString("detail") + "\n"
                    + proposal.getString("arguments") + "\nRevision "
                    + proposal.getString("revision") + "\n" + proposal.getString("policy")
                    + "\nExpires " + new java.util.Date(proposal.getLong("expires")));
    }

    // The key never leaves Android Keystore. Do not back up the sealed token.
    private String credential(String save) throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        String alias = "symbiote-client";
        if (!ks.containsAlias(alias)) {
            KeyGenerator key = KeyGenerator.getInstance("AES", "AndroidKeyStore");
            key.init(new KeyGenParameterSpec
                    .Builder(alias, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes("GCM")
                    .setEncryptionPaddings("NoPadding")
                    .build());
            key.generateKey();
        }
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        java.security.Key key = ks.getKey(alias, null);
        if (save != null) {
            cipher.init(Cipher.ENCRYPT_MODE, key);
            byte[] bytes = cipher.doFinal(save.getBytes(UTF_8));
            store.edit()
                .putString("token",
                    Base64.encodeToString(ByteBuffer.allocate(12 + bytes.length)
                                              .put(cipher.getIV())
                                              .put(bytes)
                                              .array(),
                        Base64.NO_WRAP))
                .apply();
            return save;
        }
        byte[] data = Base64.decode(store.getString("token", ""), Base64.DEFAULT);
        cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(128, data, 0, 12));
        return new String(cipher.doFinal(data, 12, data.length - 12), UTF_8);
    }
    private final Runnable tick = new Runnable() {
        public void run() {
            if (active) {
                action("tick");
                action("file_tick");
                ui.postDelayed(this, 750);
            }
        }
    };
    @Override
    protected void onResume() {
        super.onResume();
        active = true;
        JSONObject saved = null;
        if (store.contains("token"))
            try {
                saved = new JSONObject(credential(null));
            } catch (Exception e) {
                store.edit().clear().apply();
                warn("Pair this device again.");
            }
        action("resume", "credential", saved, "session", store.getString("session", ""));
        if (chosen != null) {
            action("file", "text", chosen);
            chosen = null;
        }
        ui.postDelayed(tick, 750);
    }
    @Override
    protected void onPause() {
        generation++;
        active = false;
        ui.removeCallbacks(tick);
        action("suspend");
        message.setText("");
        super.onPause();
    }
    @Override
    protected void onDestroy() {
        network.shutdown();
        super.onDestroy();
    }
    @Override
    protected void onActivityResult(int request, int result, Intent intent) {
        super.onActivityResult(request, result, intent);
        if (request == 1 && result == RESULT_OK && intent != null) {
            try (InputStream stream = getContentResolver().openInputStream(intent.getData())) {
                chosen = read(stream, 8192);
            } catch (Exception e) {
                warn("Select a UTF-8 text file up to 8 KiB.");
            }
        }
    }
    private static String read(InputStream input, int max) throws Exception {
        ByteArrayOutputStream data = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        for (int n; (n = input.read(buf)) != -1;) {
            if (data.size() + n > max)
                throw new IOException();
            data.write(buf, 0, n);
        }
        return UTF_8.newDecoder().decode(ByteBuffer.wrap(data.toByteArray())).toString();
    }
    private void action(String op, Object... args) {
        try {
            dispatch(json(args).put("op", op));
        } catch (Exception e) {
            warn("Unavailable. Check access and connection.");
        }
    }
    private void dispatch(JSONObject input) throws Exception {
        JSONObject v = new JSONObject(new String(step(input.toString().getBytes(UTF_8)), UTF_8));
        if (v.optBoolean("forget")) {
            store.edit().clear().apply();
            warn("Device expired or revoked.");
        }
        if (!v.isNull("save"))
            credential(v.getJSONObject("save").toString());
        if (active)
            render(v);
        else {
            show(paired, false);
            transcript.setText("");
            details.setText("");
            proposal = null;
        }
        if (v.optBoolean("error"))
            warn("Unavailable. Check connection, file size and grants.");
        JSONObject req = v.optJSONObject("request");
        int epoch = generation;
        if (req != null)
            network.execute(() -> request(req, epoch));
    }
    private void request(JSONObject req, int epoch) {
        HttpsURLConnection http = null;
        int status = 0;
        String data = "";
        try {
            if (epoch != generation)
                return;
            http = (HttpsURLConnection) new URL(req.getString("url")).openConnection();
            http.setInstanceFollowRedirects(false);
            http.setUseCaches(false);
            http.setConnectTimeout(4000);
            http.setReadTimeout(6500);
            if (!req.isNull("token"))
                http.setRequestProperty("Authorization", "Bearer " + req.getString("token"));
            if (!req.isNull("revision"))
                http.setRequestProperty("X-Symbiote-Revision", req.getString("revision"));
            if (!req.isNull("body")) {
                byte[] bytes = req.get("body").toString().getBytes(UTF_8);
                http.setRequestMethod("POST");
                http.setDoOutput(true);
                http.setFixedLengthStreamingMode(bytes.length);
                http.setRequestProperty("Content-Type", "application/json");
                try (OutputStream out = http.getOutputStream()) {
                    if (epoch == generation)
                        out.write(bytes);
                }
            }
            status = http.getResponseCode();
            if (status == 200)
                try (InputStream in = http.getInputStream()) {
                    data = read(in, 262144);
                }
        } catch (Exception e) {
            status = 0;
        } finally {
            if (http != null)
                http.disconnect();
        }
        JSONObject reply = json("op", "reply", "id", req.optString("id"), "kind",
            req.optString("kind"), "status", status, "data", data);
        ui.post(() -> {
            if (active && epoch == generation)
                try {
                    dispatch(reply);
                } catch (Exception e) {
                    warn("Invalid response.");
                }
        });
    }
}
