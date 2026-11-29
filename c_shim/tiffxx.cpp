/*
 * Copyright (c) 1988-1997 Sam Leffler
 * Copyright (c) 1991-1997 Silicon Graphics, Inc.
 *
 * Permission to use, copy, modify, distribute, and sell this software and
 * its documentation for any purpose is hereby granted without fee, provided
 * that (i) the above copyright notices and this permission notice appear in
 * all copies of the software and related documentation, and (ii) the names of
 * Sam Leffler and Silicon Graphics may not be used in any advertising or
 * publicity relating to the software without the specific, prior written
 * permission of Sam Leffler and Silicon Graphics.
 *
 * THE SOFTWARE IS PROVIDED "AS-IS" AND WITHOUT WARRANTY OF ANY KIND,
 * EXPRESS, IMPLIED OR OTHERWISE, INCLUDING WITHOUT LIMITATION, ANY
 * WARRANTY OF MERCHANTABILITY OR FITNESS FOR A PARTICULAR PURPOSE.
 */

/*
 * Stage 0 placeholder for libtiffxx C++ stream bridge (TIFFStreamOpen).
 * Full stream integration is wired in Stage 6 once TIFFClientOpen is complete.
 */

#include "tiffio.hxx"

TIFF *TIFFStreamOpen(const char *name, std::ostream *os) {
    (void)name;
    (void)os;
    return nullptr;
}

TIFF *TIFFStreamOpen(const char *name, std::istream *is) {
    (void)name;
    (void)is;
    return nullptr;
}
