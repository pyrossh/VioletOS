// Registers the assembler has no name for at the level this is built for (Arm ARM, DDI 0487).
#define HFGRTR_EL2      S3_4_C1_C1_4
#define HFGWTR_EL2      S3_4_C1_C1_5
#define HFGITR_EL2      S3_4_C1_C1_6
#define HDFGRTR_EL2     S3_4_C3_C1_4
#define HDFGWTR_EL2     S3_4_C3_C1_5
#define HAFGRTR_EL2     S3_4_C3_C1_6
#define HCRX_EL2        S3_4_C1_C2_2
#define LORC_EL1        S3_0_C10_C4_3
#define ICC_SRE_EL2     S3_4_C12_C9_5
#define ICH_HCR_EL2     S3_4_C12_C11_0
#define ID_AA64MMFR1_EL1 S3_0_C0_C7_1
// SCTLR_EL1: the bits that are one by default, without and with translation and both caches.
#define SCTLR_OFF       0x30d00800
#define SCTLR_ON        0x30d01805
