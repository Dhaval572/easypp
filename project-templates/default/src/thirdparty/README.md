Put third-party code here, one folder per project.

Each folder (or its `include/` sub-folder, if it has one) is added as a
*system* include path, so warnings inside third-party headers do not
break your `-Werror` build.

A folder with .c/.cpp files (in the folder itself or in its src/) is
compiled into a library, without warnings, and linked into whatever
includes its headers. Files that define main() are skipped.
