# Hardware and assembler references

Use these alongside the [porting workflow](../PORTING.md). Verify the revision
of the board and firmware before relying on register or timing details.

## Commander X16

The [X16 documentation](https://github.com/X16Community/x16-docs) includes
the machine overview, KERNAL, memory map, VERA programming guide and sound
reference. For their application in a port, see [X16 video](../x16/VIDEO.md)
and [runtime](../x16/RUNTIME.md).

## Memory layout

Use the [target data model](../tools/CC8B.md#complete-native-programs)
when sharing C objects with assembly. A desktop compiler may align fields
differently or use larger pointers. Compare named fields in host tests.
Verify each target offset with a small compiled accessor or a layout map
before using that offset in a platform adapter.

## Assembly and linking

- [ca65 manual](https://cc65.github.io/doc/ca65.html) for 6502 assembly
- [ld65 manual](https://cc65.github.io/doc/ld65.html) for linker configuration
- [da8b and as8b syntax](../tools/DA8B.md) for round trips of flat program images
