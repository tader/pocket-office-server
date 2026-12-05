"""Offline Kotlin/API-27 test fallback when Gradle cannot bind its lock socket.

Uses already-built toolkit/bridge resources and installed compiler/dependency jars.
It compiles current Chat sources; it does not build/package an APK or touch a device.
Normal Gradle tests remain the preferred check on an unrestricted host.
"""
import argparse
import os
import pathlib
import subprocess
import tempfile
import zipfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--all-chat', action='store_true')
    parser.add_argument('--test-class', help='One Chat test class name, for focused regression work')
    parser.add_argument('--evidence', type=pathlib.Path)
    args = parser.parse_args()
    root = pathlib.Path(__file__).resolve().parents[2]
    android = pathlib.Path(os.environ['POCKET_ANDROID_ROOT'])
    cache = pathlib.Path(os.environ.get('GRADLE_USER_HOME', pathlib.Path.home()/'.gradle'))/'caches/modules-2/files-2.1'
    jars = sorted(cache.rglob('*.jar'))
    compiler = next(p for p in jars if 'kotlin-compiler-embeddable/2.2.10/' in str(p))
    stdlib = next(p for p in jars if 'kotlin-stdlib/2.2.10/' in str(p))
    ordered = [compiler, stdlib] + [p for p in jars if p not in [compiler, stdlib]]
    compiler_cp = ':'.join(map(str, ordered))
    sdk = next(line.split('=', 1)[1] for line in (android/'local.properties').read_text().splitlines() if line.startswith('sdk.dir='))
    platform = pathlib.Path(sdk)/'platforms/android-36/android.jar'
    libraries = list(android.glob('*/build/intermediates/compile_library_classes_jar/debug/bundleLibCompileToJarDebug/classes.jar'))
    resources = list(android.glob('*/build/intermediates/compile_r_class_jar/debug/generateDebugRFile/R.jar'))
    runtime_resources = list((android/'chat').glob('build/intermediates/compile_and_runtime_r_class_jar/debugUnitTest/*/R.jar'))
    resources += runtime_resources
    compile_cp = compiler_cp+':'+':'.join(map(str, [platform]+libraries+resources))
    test_dir = android/'chat/src/test/java/nl/tader/chat'
    tests = sorted(test_dir.glob('*Test.kt')) if args.all_chat else [test_dir/'ActiveChatInterestTest.kt']
    if args.test_class:
        tests = [test_dir/(args.test_class+'.kt')]
        if not tests[0].is_file():
            parser.error('Unknown test class')
    sources = list((android/'chat/src/main/java').rglob('*.kt'))+tests
    logs = []
    with tempfile.TemporaryDirectory(prefix='active-chat-kotlin-') as temp:
        temp = pathlib.Path(temp)
        classes = temp/'classes'
        command = ['java', '-cp', compiler_cp, 'org.jetbrains.kotlin.cli.jvm.K2JVMCompiler', '-no-stdlib', '-no-reflect', '-jvm-target', '17', '-classpath', compile_cp, '-d', str(classes), *map(str, sources)]
        result = subprocess.run(command, text=True, capture_output=True)
        logs.append('Current Chat Kotlin compile: exit '+str(result.returncode)+'\n'+result.stdout+result.stderr)
        if result.returncode:
            print(logs[-1])
            raise SystemExit(result.returncode)
        aar_jars = []
        for n, aar in enumerate(cache.rglob('*.aar')):
            if '/androidx.test' not in str(aar):
                continue
            with zipfile.ZipFile(aar) as archive:
                if 'classes.jar' in archive.namelist():
                    output = temp/f'androidx-test-{n}.jar'
                    output.write_bytes(archive.read('classes.jar'))
                    aar_jars.append(output)
        config = android/'chat/build/intermediates/unit_test_config_directory/debugUnitTest/generateDebugUnitTestConfig/out'
        sdk_jars = pathlib.Path.home()/'.m2/repository/org/robolectric/android-all-instrumented/8.1.0-robolectric-4611349-i7'
        # Library compile R jars deliberately contain zero IDs; the test APK's
        # combined runtime R must precede them, just as in Gradle's test worker.
        test_cp = str(classes)+':'+':'.join(map(str, runtime_resources))+':'+compile_cp+':'+str(config)+':'+':'.join(map(str, aar_jars))
        command = ['java', '-Drobolectric.offline=true', '-Drobolectric.dependency.dir='+str(sdk_jars), '-cp', test_cp,
                   'org.junit.runner.JUnitCore', *['nl.tader.chat.'+test.stem for test in tests]]
        result = subprocess.run(command, cwd=android/'chat', text=True, capture_output=True)
        logs.append('API 27 Robolectric/JUnit: exit '+str(result.returncode)+'\n'+result.stdout+result.stderr)
        print('Current Chat Kotlin compile: exit 0')
        print(logs[-1])
        if args.evidence:
            args.evidence.write_text('\n'.join(logs))
        raise SystemExit(result.returncode)


if __name__ == '__main__':
    main()
