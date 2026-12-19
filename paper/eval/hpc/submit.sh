#!/usr/bin/env bash
# Run from the spectral project with the supplied CMakeLists.txt. Assumes
# an active MPI stack. The experiment driver provides a recording sbatch.
set -euo pipefail
: "${CALLS:?Run this benchmark through storage.py with its recording sbatch}"
policy=$1
run=$2
previous=${3:-}
mkdir "$run"
case "$policy" in
    live) ln -s "$PWD" "$run/source" ;;
    copy) cp -a --reflink=never . "$run/source" ;;
    link)
        options=(-ac)
        if [[ -n $previous ]]; then options+=("--link-dest=$previous/source"); fi
        rsync "${options[@]}" ./ "$run/source/"
        ;;
    *) exit 2 ;;
esac
common=(--parsable --nodes=1 --cpus-per-task=2 --time=00:05:00 --chdir "$run")
build=$(sbatch "${common[@]}" --ntasks=1 --wrap='set -eu
    cmake -S source -B build -G Ninja -DCMAKE_BUILD_TYPE=Release
    ninja -C build -j2')
sbatch "${common[@]}" --ntasks=2 --array=0-7%2 --kill-on-invalid-dep=yes \
    --dependency="afterok:${build%%;*}" --wrap='set -eu
    mkdir "$SLURM_ARRAY_TASK_ID"
    cd "$SLURM_ARRAY_TASK_ID"
    srun --mpi=pmix ../build/spectral 103 257 heat.h5'
