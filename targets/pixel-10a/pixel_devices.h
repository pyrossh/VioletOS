    // The Pixel 10a's registers (system/supervisor/supervisor.c `devices`): each page with the one
    // service that drives it, in ascending order. README.md says where the addresses come from.
    // Power: the bus to the battery's gauge and charger (I2C).
    {POWER, 0x108d0000, 0x09002000, 0},
    // Touch: its controller's own bus (SPI), and the block of pins its interrupt line is in.
    {TOUCH, 0x111d0000, 0x09000000, 0},
    {TOUCH, 0x15060000, 0x09001000, 0},
    // The pins of the three keys, for Power; Audio reads the volume keys there (pixel_wire). Read-only.
    {POWER, 0x154d0000, 0x09001000, 0},
    // Display: the link to the panel (for its brightness), the display controller, and its one layer.
    {DISPLAY, 0x19440000, 0x0c002000, 0},
    {DISPLAY, 0x19470000, 0x0c000000, 0},
    {DISPLAY, 0x19900000, 0x0c001000, 0},
