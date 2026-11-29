cmake_minimum_required(VERSION 3.16)
project(pexus_sys C)

set(CMAKE_C_STANDARD 11)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

add_library(pexus_sys STATIC
    src/sys.c
    src/process.c
    src/pty.c
    src/filewatch.c
)

target_include_directories(pexus_sys PUBLIC include)
target_compile_options(pexus_sys PRIVATE -Wall -Wextra -Werror)

# 禁止隐式网络下载：CMake 不执行 ExternalProject/FetchContent。
