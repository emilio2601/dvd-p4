# Constrained UDF 1.02 reader

## Scope

`dvd-p4-udf` is a portable `no_std` reader for the deliberately narrow
DVD-Video profile. It mounts one read-only volume and one physical partition,
walks the root and `VIDEO_TS` directories, and returns a file's single recorded
extent as an absolute disc LBA plus byte length. A directory may occupy up to
32 contiguous blocks, and a File Identifier Descriptor may straddle a block
boundary; the walk uses a fixed two-block window. It does not implement ISO 9660,
writing, sparing, virtual or metadata partitions, extended file entries,
allocation continuations, symbolic links, multiple file sets, or general UDF.

The parser never trusts a descriptor merely because it has the expected tag
identifier. It validates tag checksum, descriptor CRC bounds and value, tag
location, reserved fields used by the subset, partition bounds, allocation
type, and every addition or multiplication used to form a disc address.

## Normative basis and clause map

The UDF profile is derived from **ECMA TR/112 Part 7, Universal Disk Format
Specification Revision 1.02, first edition, December 2023**:

- clauses 2.1.1 through 2.1.4 define numeric byte order, compressed Unicode,
  dstrings, and timestamps;
- clauses 2.2.3 through 2.2.6 constrain partition, logical-volume, unallocated,
  and terminating descriptors;
- clauses 2.3.1, 2.3.2, and 2.3.4 through 2.3.6 constrain descriptor tags,
  file sets, file identifiers, ICB tags, and file entries;
- clauses 2.3.10.1 and 2.3.10.2 constrain short and long allocation
  descriptors;
- clause 6.5 defines the descriptor CRC calculation; and
- clauses 6.9 through 6.9.2 define the DVD-ROM/DVD-Video subset, including one
  volume and partition, Strategy Type 4, single-extent files, eight-bit
  compressed names, the root `VIDEO_TS` directory, and reading
  `VIDEO_TS.IFO` first.

The descriptor layouts and address semantics come from **ECMA-167, second
edition, December 1994**:

- Part 3 clauses 7.1 and 7.2 define extent descriptors and descriptor tags;
- Part 3 clauses 8.4.2, 10.2, 10.5, and 10.6 define anchor placement, the
  Anchor Volume Descriptor Pointer, Partition Descriptor, and Logical Volume
  Descriptor with Type 1 partition maps;
- Part 4 clauses 7.1 through 7.3 define extent and logical-block addresses;
- Part 4 clauses 8.5 and 8.6 define the file set and directory hierarchy; and
- Part 4 clauses 14.1, 14.4, 14.6, 14.9, and 14.14 define the File Set
  Descriptor, File Identifier Descriptor, ICB tag, File Entry, and allocation
  descriptors.

Both documents are published by Ecma International: the
[UDF 1.02 profile](https://ecma-international.org/wp-content/uploads/ECMA_TR-112-7_1st_edition_december_2023.pdf)
and [ECMA-167 second edition](https://dev.ecma-international.org/wp-content/uploads/ECMA-167_2nd_edition_december_1994.pdf).
ECMA TR/71, first edition, February 1998, independently identifies UDF 1.02 and
ECMA-167 as the UDF Bridge basis for DVD read-only media.

## Address model

The API uses distinct `DiscLba` and `PartitionLbn` types. A Type 1 partition
map selects one Partition Descriptor. Only this checked conversion produces a
physical address:

```text
disc LBA = partition starting LBA + partition logical block number
```

The mount path reads the anchor at physical LBA 256, scans the bounded Main
Volume Descriptor Sequence, resolves the File Set Descriptor through the
Logical Volume Contents Use long allocation descriptor, then retains the root
directory ICB. File Identifier Descriptors point to child ICBs. Each accepted
File Entry uses Strategy Type 4 and exactly one recorded short allocation
descriptor; its partition-relative extent becomes a checked absolute extent.

## Test independence

Synthetic descriptors are assembled from literal field offsets in the test
fixture builder. Its descriptor CRC is a bit-at-a-time reference distinct from
the production nibble-at-a-time kernel. Tests cover a complete root-to-
`VIDEO_TS/VIDEO_TS.IFO` walk, a directory whose identifiers straddle a block
boundary, the directory block bound, bad checksum, bad CRC, wrong tag
location, and unsupported allocation type.
