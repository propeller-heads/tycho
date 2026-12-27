# Gigahorse with its own Datalog programs compiled. BASE is the image of Gigahorse's Dockerfile.
ARG BASE
FROM ${BASE}
COPY compile_programs.py .
# analyse.py names the directory of the programs.
RUN python3 compile_programs.py cache
