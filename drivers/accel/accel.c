// SPDX-License-Identifier: GPL-2.0 OR MIT
#include <linux/bitfield.h>
#include <linux/io.h>
#include <linux/module.h>
#include <linux/pci.h>
#include <linux/stddef.h>

#include "gen/accel0_id.h"
#include "gen/accel0_regs.h"

#define DRV_NAME "accel"

#define REG(name) offsetof(accel0_regs_t, name)

struct accel {
	void __iomem *regs;
};

static ssize_t show_reg(struct device *dev, char *buf, unsigned int reg)
{
	struct accel *acc = dev_get_drvdata(dev);

	return sysfs_emit(buf, "0x%08x\n", ioread32(acc->regs + reg));
}

static ssize_t store_reg(struct device *dev, const char *buf, size_t count,
			 unsigned int reg)
{
	struct accel *acc = dev_get_drvdata(dev);
	u32 val;
	int ret;

	ret = kstrtou32(buf, 0, &val);
	if (ret)
		return ret;
	iowrite32(val, acc->regs + reg);
	return count;
}

#define ACCEL_RO(name, reg)						\
static ssize_t name##_show(struct device *dev,				\
			   struct device_attribute *attr, char *buf)	\
{									\
	return show_reg(dev, buf, REG(reg));				\
}									\
static DEVICE_ATTR_RO(name)

#define ACCEL_RW(name, reg)						\
static ssize_t name##_show(struct device *dev,				\
			   struct device_attribute *attr, char *buf)	\
{									\
	return show_reg(dev, buf, REG(reg));				\
}									\
static ssize_t name##_store(struct device *dev,				\
			    struct device_attribute *attr,		\
			    const char *buf, size_t count)		\
{									\
	return store_reg(dev, buf, count, REG(reg));			\
}									\
static DEVICE_ATTR_RW(name)

ACCEL_RO(version, VERSION);
ACCEL_RO(cycles, CYCLES);
ACCEL_RO(sum, SUM);
ACCEL_RW(scratch, SCRATCH);
ACCEL_RW(op_a, OP_A);
ACCEL_RW(op_b, OP_B);

static struct attribute *accel_attrs[] = {
	&dev_attr_version.attr,
	&dev_attr_cycles.attr,
	&dev_attr_sum.attr,
	&dev_attr_scratch.attr,
	&dev_attr_op_a.attr,
	&dev_attr_op_b.attr,
	NULL,
};
ATTRIBUTE_GROUPS(accel);

static int accel_selftest(struct pci_dev *pdev, struct accel *acc)
{
	u32 sum;

	iowrite32(40, acc->regs + REG(OP_A));
	iowrite32(2, acc->regs + REG(OP_B));
	sum = ioread32(acc->regs + REG(SUM));
	if (sum != 42) {
		dev_err(&pdev->dev, "self-test failed: 40 + 2 = %u\n", sum);
		return -EIO;
	}
	return 0;
}

static int accel_probe(struct pci_dev *pdev, const struct pci_device_id *id)
{
	struct accel *acc;
	u32 magic, version;
	int ret;

	acc = devm_kzalloc(&pdev->dev, sizeof(*acc), GFP_KERNEL);
	if (!acc)
		return -ENOMEM;

	ret = pcim_enable_device(pdev);
	if (ret)
		return ret;

	ret = pcim_iomap_regions(pdev, BIT(0), DRV_NAME);
	if (ret)
		return ret;
	acc->regs = pcim_iomap_table(pdev)[0];

	magic = ioread32(acc->regs + REG(MAGIC));
	if (magic != ACCEL0_REGS__MAGIC__VALUE_reset) {
		dev_err(&pdev->dev, "bad magic 0x%08x\n", magic);
		return -ENODEV;
	}

	ret = accel_selftest(pdev, acc);
	if (ret)
		return ret;

	version = ioread32(acc->regs + REG(VERSION));
	pci_set_drvdata(pdev, acc);
	dev_info(&pdev->dev, "v%u.%u, BAR0 %pR\n",
		 (u32)FIELD_GET(ACCEL0_REGS__VERSION__MAJOR_bm, version),
		 (u32)FIELD_GET(ACCEL0_REGS__VERSION__MINOR_bm, version),
		 &pdev->resource[0]);
	return 0;
}

static void accel_remove(struct pci_dev *pdev)
{
	pci_disable_sriov(pdev);
}

static const struct pci_device_id accel_ids[] = {
	{ PCI_DEVICE(ACCEL0_PCI_VENDOR_ID, ACCEL0_PCI_DEVICE_ID) },
	{ }
};
MODULE_DEVICE_TABLE(pci, accel_ids);

static struct pci_driver accel_driver = {
	.name		= DRV_NAME,
	.id_table	= accel_ids,
	.probe		= accel_probe,
	.remove		= accel_remove,
	.sriov_configure = pci_sriov_configure_simple,
	.dev_groups	= accel_groups,
};
module_pci_driver(accel_driver);

MODULE_DESCRIPTION("Driver for the accel chips");
MODULE_LICENSE("Dual MIT/GPL");
