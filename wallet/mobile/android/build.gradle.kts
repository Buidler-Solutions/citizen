allprojects {
    repositories {
        google()
        mavenCentral()
    }
}

val newBuildDir: Directory =
    rootProject.layout.buildDirectory
        .dir("../../build")
        .get()
rootProject.layout.buildDirectory.value(newBuildDir)

subprojects {
    val newSubprojectBuildDir: Directory = newBuildDir.dir(project.name)
    project.layout.buildDirectory.value(newSubprojectBuildDir)
}
subprojects {
    project.evaluationDependsOn(":app")
}

// Published plugins (wasm_run_flutter 0.1.0) predate two AGP requirements:
// every library module needs a namespace, and their own compileSdk is older
// than the AndroidX libraries they pull in. Normalise both before AGP reads
// them. Kept reflective so the root script does not need the Android Gradle
// Plugin on its own classpath.
fun Project.configureAndroidLibrary() {
    val androidExtension = extensions.findByName("android") ?: return
    val methods = androidExtension.javaClass.methods
    val namespace = methods
        .firstOrNull { it.name == "getNamespace" && it.parameterCount == 0 }
        ?.invoke(androidExtension) as? String
    if (namespace.isNullOrEmpty()) {
        methods
            .firstOrNull { it.name == "setNamespace" && it.parameterCount == 1 }
            ?.invoke(androidExtension, project.group.toString())
    }
    val requiredSdk = 36
    val getter = methods.firstOrNull {
        it.name == "getCompileSdkVersion" && it.parameterCount == 0
    }
    val currentValue = getter?.invoke(androidExtension)
    val current = when (currentValue) {
        is String -> currentValue.removePrefix("android-").toIntOrNull() ?: 0
        is Int -> currentValue
        else -> 0
    }
    if (current < requiredSdk) {
        val setter = methods.firstOrNull {
            it.name == "setCompileSdkVersion" && it.parameterCount == 1 &&
                (it.parameterTypes[0] == String::class.java ||
                    it.parameterTypes[0] == Int::class.javaPrimitiveType)
        }
        if (setter != null) {
            val argument = if (setter.parameterTypes[0] == String::class.java) {
                "android-$requiredSdk"
            } else {
                requiredSdk
            }
            setter.invoke(androidExtension, argument)
        }
    }
}

subprojects {
    if (state.executed) {
        configureAndroidLibrary()
    } else {
        afterEvaluate { configureAndroidLibrary() }
    }
}

tasks.register<Delete>("clean") {
    delete(rootProject.layout.buildDirectory)
}
