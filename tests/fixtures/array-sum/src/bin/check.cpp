#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <vector>
#include <mpi.h>
#include <omp.h>

int main(int argc, char **argv) {
    int level, rank, ranks;
    MPI_Init_thread(&argc, &argv, MPI_THREAD_FUNNELED, &level);
    MPI_Comm_rank(MPI_COMM_WORLD, &rank);
    MPI_Comm_size(MPI_COMM_WORLD, &ranks);
    const char *task = std::getenv("SLURM_ARRAY_TASK_ID");
    const int size = 2*1024*1024;
    std::ifstream in("data/input.bin", std::ios::binary);
    std::vector<unsigned char> data(size/ranks);
    if (!task || argc != 2 || !in.seekg(rank*data.size()).read((char*)data.data(), data.size()))
        MPI_Abort(MPI_COMM_WORLD, 3);
    int threads = 0, total = 0;
    long long partial = 0, sum = 0;
#pragma omp parallel reduction(+:threads,partial)
    {
        ++threads;
#pragma omp for
        for (int i=0; i<(int)data.size(); ++i) partial += data[i];
    }
    MPI_Allreduce(&threads, &total, 1, MPI_INT, MPI_SUM, MPI_COMM_WORLD);
    MPI_Allreduce(&partial, &sum, 1, MPI_LONG_LONG, MPI_SUM, MPI_COMM_WORLD);
    if (rank == 0) {
        auto result = std::fopen("result.txt", "wx");
        if (!result) MPI_Abort(MPI_COMM_WORLD, 4);
        std::fprintf(result, "%s %s %d %d %lld\n", argv[1], task, ranks, total, sum);
        if (std::fclose(result)) MPI_Abort(MPI_COMM_WORLD, 5);
        std::printf("%s task %s ranks %d threads %d sum %lld\n", argv[1], task, ranks, total, sum);
    }
    MPI_Finalize();
    return level < MPI_THREAD_FUNNELED || ranks != 2 || total != 4 || sum != 267386880;
}
