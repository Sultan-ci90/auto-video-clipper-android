-keep class com.autoclipper.android.NativeBridge { *; }
-keep class com.autoclipper.android.AndroidJsBridge { *; }
-keepclassmembers class com.autoclipper.android.AndroidJsBridge {
    @android.webkit.JavascriptInterface <methods>;
}
-keep class com.yausername.** { *; }
