# Classroom pilot

Allow 30 minutes. Use the same Linux x86-64 Easypp archive for the student and
instructor. Give the student the archive, its checksum, and this handout.
Let them work through the tasks independently and note when they need help.

## Student tasks

1. Verify and extract the archive with the [installation instructions](releasing.md#installing-a-release).
   Run `easypp --version` and `easypp doctor`.
2. Work through [the score assignment](getting-started.md#your-first-assignment)
   in an empty directory. Show that `easypp run` prints `42` and that the
   test passes. Note which diagnostics helped you fix the include and linker
   errors along the way.
3. Run `easypp test --results feedback.md`. Change the implementation so the
   function returns its input, then run `easypp test --results failed.md`.
   Use the two reports to explain what changed. Restore the passing implementation.
4. In a separate fresh project, try a build with a dependency that has been
   declared but has no project-local Conan metadata.

   ```sh
   easypp new dependency-check
   cd dependency-check
   printf '[requires]\nzlib/1.3.1\n' > conanfile.txt
   easypp build --release --no-provision
   ```

   Read the error and write down which command it suggests. Leave the project
   there so this exercise requires no package installation.

## Instructor tasks

Use separate reference and submission checkouts and follow
[the grading instructions](getting-started.md#grading-an-assignment). Record
the reference build, grade the passing submission, and repeat with the
incorrect implementation from step 3. Then change the instructor test in
the submission checkout and try again. Confirm that the last run reports an
environment mismatch before it compiles and that the earlier incorrect
implementation produces an ordinary test failure.

## Pilot record

Record the Easypp version, Linux distribution, compiler, and whether each
task succeeded independently. Capture the first command where help was
needed and the output the participant saw. Ask the instructor whether they
could distinguish a passing test, a failing test, and a setup or build error
from the feedback alone.
