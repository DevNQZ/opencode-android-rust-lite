# Keep Android entry points and JS bridge methods
-keep class com.opencode.android.** { *; }
-keepclassmembers class com.opencode.android.MainActivity$AndroidBridge {
    @android.webkit.JavascriptInterface <methods>;
}
-keepattributes JavascriptInterface, *Annotation*

# Drop verbose Log.d / Log.v calls in release builds to reduce runtime overhead
-assumenosideeffects class android.util.Log {
    public static int d(...);
    public static int v(...);
}

# Remove unused metadata
-dontwarn kotlin.**
-dontwarn kotlinx.**
