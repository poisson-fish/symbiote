#include "../bridge.h"

#include <jni.h>
#include <stdlib.h>
#include <string.h>

// Use byte arrays to preserve standard UTF-8 through JNI.
JNIEXPORT jbyteArray JNICALL Java_org_symbiote_mobile_MainActivity_step(JNIEnv* env, jclass clazz,
                                                                        jbyteArray bytes) {
    jsize n = (*env)->GetArrayLength(env, bytes);
    if (n > 1024 * 1024) return NULL;
    char* input = calloc(n + 1, 1);
    if (!input) return NULL;
    (*env)->GetByteArrayRegion(env, bytes, 0, n, (jbyte*)input);
    char* output = sym_step(input);
    free(input);
    jsize len = (jsize)strlen(output);
    jbyteArray result = (*env)->NewByteArray(env, len);
    if (result) (*env)->SetByteArrayRegion(env, result, 0, len, (const jbyte*)output);
    sym_free(output);
    return result;
}
