// Benchmark-only Linux thread affinity; the JVM and Lucene remain unmodified.
#define _GNU_SOURCE
#include <jni.h>
#include <sched.h>
#include <errno.h>
#include <string.h>

JNIEXPORT void JNICALL Java_LuceneBench_pinCpu(JNIEnv *env, jclass cls, jint cpu) {
    (void)cls;
    if (cpu < 0 || cpu >= CPU_SETSIZE) {
        (*env)->ThrowNew(env, (*env)->FindClass(env, "java/lang/IllegalArgumentException"),
                       "CPU exceeds affinity mask");
        return;
    }
    cpu_set_t mask;
    CPU_ZERO(&mask);
    CPU_SET(cpu, &mask);
    if (sched_setaffinity(0, sizeof(mask), &mask) != 0) {
        (*env)->ThrowNew(env, (*env)->FindClass(env, "java/io/IOException"), strerror(errno));
    }
}
