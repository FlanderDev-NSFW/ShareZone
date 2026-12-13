# JNA finds native functions and Structure fields by reflection, and UniFFI's generated
# Kotlin is called back from Rust through JNA callbacks: keep both intact.
-keep class com.sun.jna.** { *; }
-keepclassmembers class * extends com.sun.jna.** { public *; }
-keep class uniffi.** { *; }
-dontwarn java.awt.**
-dontwarn com.sun.jna.**
