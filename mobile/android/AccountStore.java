package dev.outpost.android;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** The platform keeps the AES key. Only authenticated ciphertext and its IV
 * go into private app preferences. The app has backups disabled. */
final class AccountStore {
    private static final String KEY = "dev.outpost.android.login.v1";

    static synchronized String perform(Context context, String operation, String value) throws Exception {
        SharedPreferences prefs = context.getSharedPreferences(KEY, Context.MODE_PRIVATE);
        if ("read".equals(operation) && !prefs.contains("login")) return null;
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        if ("clear".equals(operation)) {
            if (!prefs.edit().clear().commit()) throw new IOException("Unable to remove login");
            if (store.containsAlias(KEY)) store.deleteEntry(KEY);
            return null;
        }
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        if ("write".equals(operation)) {
            if (!store.containsAlias(KEY)) {
                KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
                generator.init(new KeyGenParameterSpec.Builder(KEY,
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256).build());
                generator.generateKey();
            }
            cipher.init(Cipher.ENCRYPT_MODE, (SecretKey) store.getKey(KEY, null));
            byte[] encrypted = cipher.doFinal(value.getBytes(StandardCharsets.UTF_8));
            boolean stored = prefs.edit()
                .putString("iv", Base64.encodeToString(cipher.getIV(), Base64.NO_WRAP))
                .putString("login", Base64.encodeToString(encrypted, Base64.NO_WRAP)).commit();
            if (!stored) throw new IOException("Unable to save login");
            return null;
        }
        if (!"read".equals(operation)) throw new IllegalArgumentException();
        byte[] iv = Base64.decode(prefs.getString("iv", ""), Base64.NO_WRAP);
        byte[] encrypted = Base64.decode(prefs.getString("login", ""), Base64.NO_WRAP);
        cipher.init(Cipher.DECRYPT_MODE, (SecretKey) store.getKey(KEY, null), new GCMParameterSpec(128, iv));
        return new String(cipher.doFinal(encrypted), StandardCharsets.UTF_8);
    }
}
