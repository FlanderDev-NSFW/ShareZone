// A minimal stand-in for Microsoft's fxc.exe: compiles GPUI's HLSL with whatever
// d3dcompiler_47.dll the system has (Wine's own, when cross-building on Linux).
// Usage: shaderc.exe <file.hlsl> <entry point> <profile> <out.cso>
#define COBJMACROS
#define INITGUID
#include <windows.h>
#include <d3dcompiler.h>
#include <stdio.h>

int wmain(int argc, wchar_t **argv) {
    if (argc != 5) return 2;
    char entry[128], profile[32];
    wcstombs(entry, argv[2], sizeof entry);
    wcstombs(profile, argv[3], sizeof profile);
    ID3DBlob *code = NULL, *errors = NULL;
    HRESULT hr = D3DCompileFromFile(argv[1], NULL, D3D_COMPILE_STANDARD_FILE_INCLUDE, entry, profile,
                                    D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &errors);
    if (errors) fprintf(stderr, "%s", (char *)ID3D10Blob_GetBufferPointer(errors));
    if (FAILED(hr)) {
        fprintf(stderr, "%s: 0x%08lx\n", entry, (unsigned long)hr);
        return 1;
    }
    FILE *f = _wfopen(argv[4], L"wb");
    if (!f) return 1;
    size_t n = ID3D10Blob_GetBufferSize(code);
    int ok = fwrite(ID3D10Blob_GetBufferPointer(code), 1, n, f) == n;
    return fclose(f) == 0 && ok ? 0 : 1;
}
