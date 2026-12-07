// Windows substitutes for the parts of the portable core that corelibs Foundation lacks; the
// application sources compile unchanged.
//
// `MioDiagnosticsExport` reads `utsname().machine` through <sys/utsname.h>, which Windows has no
// equivalent of. The export only needs a machine name, so the harness declares the same shape and
// fills it with the processor the tests were compiled for.

/// The one field the diagnostics export reads.
struct utsname {
    var machine: (CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar, CChar) = (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)
}

func uname(_ info: inout utsname) {
    #if arch(x86_64)
    let machine = "x86_64-pc-windows-msvc"
    #elseif arch(arm64)
    let machine = "aarch64-pc-windows-msvc"
    #else
    let machine = "unknown-pc-windows-msvc"
    #endif
    withUnsafeMutablePointer(to: &info.machine) { pointer in
        pointer.withMemoryRebound(to: CChar.self, capacity: 65) { bytes in
            for (index, byte) in machine.utf8.enumerated() where index < 64 {
                bytes[index] = CChar(bitPattern: byte)
            }
        }
    }
}
